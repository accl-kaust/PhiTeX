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
use crate::order::SegId;
use crate::sched::Worker;
use crate::values::{Field, FxHashMap, ValueId};

/// The state a node starts from: the value of each field it is given
/// (none: the field has none there), as it reaches the node. A field left
/// out is read from the line.
#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct Start {
    fields: FxHashMap<Field, Option<ValueId>>,
    /// The node is expected to be claimed by one before it: it does not
    /// run until the front reaches it unclaimed.
    claimed: bool,
    /// Or what a guide says of the text where the node stands
    /// ([`crate::guide`]): every other field too.
    trail: Option<OnTrail>,
}

/// Place `.1` of a guide's trail, with what is otherwise for the node.
#[derive(Clone)]
struct OnTrail(Arc<crate::guide::Trail>, u32, Option<Arc<crate::guide::Over>>);

impl PartialEq for OnTrail {
    fn eq(&self, o: &OnTrail) -> bool {
        Arc::ptr_eq(&self.0, &o.0) && self.1 == o.1
    }
}

impl Eq for OnTrail {}

impl std::fmt::Debug for OnTrail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "piece {}", self.1)
    }
}

impl Start {
    #[must_use]
    pub fn new(fields: impl IntoIterator<Item = (Field, Option<ValueId>)>) -> Start {
        Start {
            fields: fields.into_iter().collect(),
            claimed: false,
            trail: None,
        }
    }

    /// Of a node a node before it is expected to claim.
    #[must_use]
    pub fn claimed() -> Start {
        Start {
            fields: FxHashMap::default(),
            claimed: true,
            trail: None,
        }
    }

    /// The state a guide says piece `k` begins with.
    pub(crate) fn on_trail(t: Arc<crate::guide::Trail>, k: u32, over: Option<Arc<crate::guide::Over>>) -> Start {
        Start {
            fields: FxHashMap::default(),
            claimed: false,
            trail: Some(OnTrail(t, k, over)),
        }
    }

    /// What the node reads of `f`, where the start answers it.
    pub(crate) fn look(&self, eng: &Engine, f: Field) -> Option<Option<ValueId>> {
        match &self.trail {
            Some(OnTrail(t, k, over)) => match over.as_ref().and_then(|o| o.get(&f)) {
                Some(&x) if t.has(eng, f) => Some(x),
                _ => t.get(eng, f, *k),
            },
            None => self.get(f),
        }
    }

    /// Whether a read made before the node was given this start saw what it
    /// says (one given at its first run: no read is older).
    pub(crate) fn agrees(&self, eng: &Engine, rd: &ReadRec) -> bool {
        let (Some(_), Some(f)) = (&self.trail, rd.kind().field()) else {
            return true;
        };
        let p = rd.path();
        if crate::read::is_derived(eng, p) {
            return false;
        }
        let value = crate::read::through_aliases(eng, self.look(eng, f).flatten());
        let r = crate::read::Reaching {
            value,
            by: None,
            provisional: false,
        };
        let x = crate::read::through(eng, r, p);
        x == rd.seen() || x == crate::read::through_aliases(eng, rd.seen())
    }

    /// Whether it may answer a read of `f`.
    pub(crate) fn has(&self, eng: &Engine, f: Field) -> bool {
        match &self.trail {
            Some(OnTrail(t, ..)) => t.has(eng, f),
            None => self.fields.contains_key(&f),
        }
    }

    #[must_use]
    pub fn is_claimed(&self) -> bool {
        self.claimed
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
    pub(crate) fn answers(&self, eng: &Engine, me: &Node, rd: &ReadRec) -> bool {
        match *rd.kind() {
            ReadKind::Field { f, at } => {
                (at == Anchor::Me || me.parent.is_some_and(|p| at == Anchor::Before(p))) && self.has(eng, f)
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
    /// What the loop-back reads (`At::Final`) begin from, by field.
    pub(crate) finals: crate::lock::Lock<FxHashMap<Field, Option<ValueId>>>,
    /// The ids an earlier build gave its placed nodes, by their key
    /// (`Engine::seed_key`), and how many ids it gave: a value that names a
    /// node names the same one here (a measure's, `Engine::set_ids`).
    pub(crate) ids: crate::lock::Mx<FxHashMap<u64, Vec<u64>>>,
    pub(crate) ids_n: AtomicU64,
    /// The nodes that wait to be claimed, let go as the front reaches one.
    kept: crate::lock::Mx<Vec<NodeId>>,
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
            finals: crate::lock::Lock::new(FxHashMap::default()),
            kept: crate::lock::Mx::new(Vec::new()),
            ids: crate::lock::Mx::new(FxHashMap::default()),
            ids_n: AtomicU64::new(0),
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
    };
    if at_front() {
        return false;
    }
    if node.start.lock().is_none() {
        let guided = (node.start_again.swap(false, Ordering::SeqCst) || node.record().is_none())
            .then(|| crate::guide::start_for(eng, node.id))
            .flatten();
        let given = eng.front.given.read().clone();
        let Some(s) = guided.or_else(|| given.and_then(|g| g(eng, node.id, node.op(), &node.args()))) else {
            // (the guide has yet to come to it: asked again at its next
            // turn, and queued for one when the guide does, `guide::offer`)
            if node.record().is_none() && crate::guide::may_come(eng, node.id) {
                node.start_asked.store(false, Ordering::Release);
                node.start_missed.store(true, Ordering::Release);
            }
            return false;
        };
        *node.start.lock() = Some(s);
    }
    if node.start.lock().as_ref().is_some_and(|s| s.claimed) {
        *node.start.lock() = None;
        // (one that ran already is left as it is)
        return node.record().is_none();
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

/// Lets go a node kept ([`keep`]). (One still `Running`, its
/// worker about to put it back, is left: that worker moves the front after.)
fn let_go(eng: &Engine, w: Option<&Worker>, n: &Arc<Node>) {
    if n.start_kept.load(Ordering::SeqCst) && n.state() == State::Dirty && n.start_kept.swap(false, Ordering::SeqCst) {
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
/// is checked once (`check`).
pub(crate) fn defers(eng: &Engine, n: &Node, wake: &Wake) -> bool {
    let (Cause::Changed { field, .. } | Cause::Rebind { field, .. }) = wake.cause else {
        return false;
    };
    n.on_start.load(Ordering::SeqCst) && n.start.lock().as_ref().is_some_and(|s| s.has(eng, field))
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

/// The node the front stands at.
pub(crate) fn front_node(eng: &Engine) -> Option<&Arc<Node>> {
    let i = eng.front.at.load(Ordering::Acquire).checked_sub(1)?;
    eng.placed_node(NodeId::from_raw(i))
}

pub(crate) fn wake(eng: &Engine, field: Field) -> Wake {
    Wake {
        by: None,
        cause: Cause::Changed { field, site: None },
        at_ns: eng.now_ns(),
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
    if !n.start_checked.load(Ordering::SeqCst) {
        return;
    }
    let stands = verify_reads(eng, w, n);
    // (unsettled until here, `unsettled`)
    n.start_checked.store(false, Ordering::SeqCst);
    if stands {
        eng.front.stood.fetch_add(1, Ordering::Relaxed);
    }
    // (whatever the answer: a run that committed meanwhile let go who waited
    // then, and one may have come to wait since)
    crate::sched::release_waiting(eng, Some(w), n.id);
}

/// Whether `n` rests on answers of its start the line has not confirmed: to
/// one that waits for it, it has yet to settle.
pub(crate) fn unsettled(n: &Node) -> bool {
    n.on_start.load(Ordering::SeqCst) || n.start_checked.load(Ordering::SeqCst)
}

fn verify_reads(eng: &Engine, w: &Worker, n: &Arc<Node>) -> bool {
    let (Some(s), Some(r)) = (n.start.lock().clone(), n.run_record()) else {
        return false;
    };
    if n.state() != State::Clean {
        return false;
    }
    let mut memo = crate::node::HoldMemo::default();
    let moved = r.scope_moved(eng);
    let bad = r.reads.iter().find(|rd| {
        rd.kind().field().is_some_and(|f| s.has(eng, f))
            && (!r.read_holds(eng, n, rd, moved, &mut memo) || !crate::commit::witnessed(eng, n, &r, rd))
    });
    if let Some(rd) = bad {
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
        }
        let f = rd.kind().field().unwrap_or(eng.depth_field);
        crate::sched::mark_stale_now(eng, Some(w), n, wake(eng, f));
        return false;
    }
    true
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
    // (the last node looked at, looked at again: the rest of its segment
    // after it, then the segments after)
    let mut last = fr
        .at
        .load(Ordering::Acquire)
        .checked_sub(1)
        .and_then(|i| eng.placed_node(NodeId::from_raw(i)));
    let mut ids: Vec<NodeId> = last.iter().map(|n| n.id).collect();
    let mut seg = eng.order.first();
    loop {
        for &id in &ids {
            let n = eng.node(id);
            last = Some(n);
            if let Some(w) = w
                && eng.guide.reached(id)
            {
                // (any but the first may take it: one started if none is,
                // and all looked for)
                w.shared.wake_one();
                w.shared.wake_all();
            }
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
                fr.at.store(id.raw() + 1, Ordering::SeqCst);
                fence(Ordering::SeqCst);
            }
            if !past {
                check(eng, w, n);
                let_go(eng, w, n);
            }
            if stops {
                return;
            }
        }
        ids.clear();
        if let Some(n) = last {
            seg = Some(rest_of_segment(eng, n, &mut ids));
        } else if let Some(s) = seg {
            // (the line's first segment)
            ids.extend(eng.seg(s).inner.read().nodes.values().copied());
        }
        while ids.is_empty() {
            let Some(next) = seg.and_then(|s| eng.order.next(s, eng.seg(s).lo)) else {
                fr.at.store(last.map_or(0, |n| n.id.raw() + 1), Ordering::Release);
                return;
            };
            ids.extend(eng.seg(next).inner.read().nodes.values().copied());
            seg = Some(next);
        }
    }
}

/// The nodes after `n` in its segment, by where `n` stands under that
/// segment's lock: a split or a rebalance moves the labels, and from a
/// label read before it the nodes moved below would be passed unseen. A
/// node gone: from its last label (what is passed over is checked at the
/// quiet point).
fn rest_of_segment(eng: &Engine, n: &Node, ids: &mut Vec<NodeId>) -> SegId {
    loop {
        let sid = n.seg_hint();
        let inner = eng.seg(sid).inner.read();
        let p = n.pos_hint();
        if inner.nodes.get(&p) != Some(&n.id) && n.state() != State::Gone {
            continue;
        }
        ids.extend(inner.nodes.range((Excluded(p), Unbounded)).map(|(_, &x)| x));
        return sid;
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
                let_go(eng, Some(w), n);
            }
        }
    }
}

/// Nothing has ended for a while and nothing else can begin: the runs at
/// work on their starts are told, and ask the line. The front does not come
/// to one past the settling layer's frontier, and the layer may be waiting
/// for it; on a wrong start it may go round for ever. (Only that a run ends
/// rests on this, no result: a start may be checked at any time.) Whether
/// there was one.
pub(crate) fn check_at_work(eng: &Engine, w: &Worker, at_work: impl Iterator<Item = u64>) -> bool {
    if !eng.front.on.load(Ordering::Acquire) {
        return false;
    }
    let mut any = false;
    for x in at_work.filter_map(|x| x.checked_sub(1)) {
        if let Some(n) = eng.placed_node(NodeId::from_raw(x))
            && n.on_start.load(Ordering::SeqCst)
        {
            check(eng, Some(w), n);
            any = true;
        }
    }
    any
}

/// The evaluation's end: no start outlives it.
pub(crate) fn end(eng: &Engine) {
    if !eng.front.on.swap(false, Ordering::AcqRel) {
        return;
    }
    // (`PHITEX_END_CHECK=1`, a check: every read of every clean node asked
    // again, `crate::Engine::unheld`)
    if std::env::var_os("PHITEX_END_CHECK").is_some() {
        for l in eng.unheld() {
            eprintln!("end-check: {l}");
        }
    }
    eng.guide.clear();
    eng.front.at.store(0, Ordering::Release);
    eng.front.began.lock().clear();
    *eng.front.given.write() = None;
    eng.front.held.write().clear();
    eng.front.finals.write().clear();
    eng.front.ids.lock().clear();
    eng.front.ids_n.store(0, Ordering::Release);
    eng.front.kept.lock().clear();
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
            n.start_asked.store(false, Ordering::Release);
            n.start_kept.store(false, Ordering::Release);
            n.start_missed.store(false, Ordering::Release);
            n.start_again.store(false, Ordering::Release);
            n.guess_missed.store(false, Ordering::Release);
        }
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
                    "node {} ({}) start {} runs {}: {} {:?} seen {} now {} {}",
                    n.id.raw(),
                    self.op(n.op()).name(),
                    n.start.lock().is_some(),
                    n.runs.load(Ordering::Relaxed),
                    rd.kind().field().map(|f| v.render(f.0)).unwrap_or_default(),
                    *rd.kind(),
                    show(rd.seen()),
                    show(crate::read::answer(self, n, rd.kind(), rd.path())),
                    crate::read::scopes_told(self, n.id),
                ));
            }
        }
        out
    }
}
