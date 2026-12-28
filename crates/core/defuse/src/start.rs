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
use crate::values::{Field, FxHashMap, FxHashSet, ValueId};

/// A value and the node that defined it, none for none.
pub type Defined = (Option<ValueId>, Option<NodeId>);

/// The state a node starts from: the value of each field it is given
/// (none: the field has none there), as it reaches the node. A field left
/// out is read from the line.
#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct Start {
    fields: FxHashMap<Field, Option<ValueId>>,
    /// What reaches other nodes than its own place, where it reads there
    /// (`At::Before`, `At::AfterOwn`, the last flag), and the node that
    /// defined it, which such a read gives too.
    at: FxHashMap<(Field, NodeId, bool), Defined>,
    /// The fields of `at`.
    at_fields: FxHashSet<Field>,
    /// The node is expected to be claimed by one before it: it does not
    /// run until the front reaches it unclaimed.
    claimed: bool,
    /// Or what a guide says of the text where the node stands
    /// ([`crate::guide`]): every other field too.
    trail: Option<OnTrail>,
}

/// Place `.1` of a guide's trail, with what is otherwise for the node, made
/// when `.3` fields were struck off (`Trail::has`).
#[derive(Clone)]
struct OnTrail(Arc<crate::guide::Trail>, u32, Option<Arc<crate::guide::Over>>, u32);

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

    /// The state a guide says piece `k` begins with.
    pub(crate) fn on_trail(t: Arc<crate::guide::Trail>, k: u32, over: Option<Arc<crate::guide::Over>>) -> Start {
        let struck = t.struck();
        Start {
            trail: Some(OnTrail(t, k, over, struck)),
            ..Start::default()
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

    /// What it says of other nodes' places ([`Start::with_at`]).
    pub fn iter_at(&self) -> impl Iterator<Item = (Field, NodeId, bool, Defined)> + '_ {
        self.at.iter().map(|(&(f, n, own), &x)| (f, n, own, x))
    }

    pub(crate) fn roots(&self, keep: &mut dyn FnMut(ValueId)) {
        let at = self.iter_at().map(|(f, _, _, x)| (f, x.0));
        for (f, x) in self.iter().chain(at) {
            keep(f.0);
            x.into_iter().for_each(&mut *keep);
        }
    }

    /// What the node reads of `f` where it stands, where the start says.
    pub(crate) fn look(&self, eng: &Engine, f: Field) -> Option<Option<ValueId>> {
        if !self.has(eng, f) {
            return None;
        }
        match &self.trail {
            Some(OnTrail(t, k, over, struck)) => match over.as_ref().and_then(|o| o.get(&f)) {
                Some(&x) => Some(x),
                None => t.get(eng, f, *k, *struck),
            },
            None => self.get(f),
        }
    }

    /// Whether it answers a read of `f` where the node stands. Never the
    /// scope depth: what a run closes is filed at its commit, before its
    /// start is checked, and the walks of a change of brackets take the
    /// brackets on the line to fit one another; a node that closed, on a
    /// wrong start, a scope the line had not open left readers after it that
    /// no change asked again (a wrong PDF, found on the skeleton's starts).
    pub(crate) fn has(&self, eng: &Engine, f: Field) -> bool {
        f != eng.depth_field
            && match &self.trail {
                Some(OnTrail(t, .., struck)) => t.has(eng, f, *struck),
                None => self.fields.contains_key(&f),
            }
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
        match at {
            // (who defines it the line alone says, `Ctx::def_site`)
            Anchor::Me => rd.path() != crate::read::SITE && self.has(eng, f),
            Anchor::Before(n) => (me.parent == Some(n) && self.has(eng, f)) || self.look_at(f, n, false).is_some(),
            Anchor::AfterOwn(n) => self.look_at(f, n, true).is_some(),
            Anchor::End(_) | Anchor::Final => false,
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
    pub(crate) failed: crate::lock::Mx<Vec<Failed>>,
    /// The nodes taken off their starts and not settled since: asked, put
    /// back (`early`), or run again.
    asking: crate::lock::Mx<Vec<NodeId>>,
    /// The nodes put back on their starts: the line did not say what the
    /// start does, and a node before them was not settled ([`verify`]).
    early: crate::lock::Mx<Vec<NodeId>>,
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
    /// The field the guide gave up over (raw value plus one).
    redo: AtomicU64,
    /// The fields each node's runs read, by where, while noted
    /// ([`Engine::note_reads`]).
    pub(crate) wide: AtomicBool,
    pub(crate) ever: crate::lock::Mx<FxHashMap<NodeId, FxHashSet<(Field, Anchor)>>>,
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
    /// `rec`, node `n`'s run in: its reads noted, where asked.
    pub(crate) fn note_reads(&self, n: NodeId, rec: &crate::node::RunRecord) {
        if !self.wide.load(Ordering::Relaxed) {
            return;
        }
        self.ever
            .lock()
            .entry(n)
            .or_default()
            .extend(rec.reads.iter().filter_map(|rd| match *rd.kind() {
                ReadKind::Field { f, at } => Some((f, at)),
                _ => None,
            }));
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
            moving: AtomicBool::new(false),
            again: AtomicBool::new(false),
            began: crate::lock::Mx::new(Vec::new()),
            asking: crate::lock::Mx::new(Vec::new()),
            early: crate::lock::Mx::new(Vec::new()),
            early_n: std::sync::atomic::AtomicUsize::new(0),
            stands: AtomicBool::new(false),
            decide: AtomicU64::new(0),
            wide: AtomicBool::new(false),
            ever: crate::lock::Mx::new(FxHashMap::default()),
            failed: crate::lock::Mx::new(Vec::new()),
            commits: AtomicU64::new(0),
            quiet_at: AtomicU64::new(0),
            used: AtomicU64::new(0),
            stood: AtomicU64::new(0),
            refuted: AtomicU64::new(0),
            redo: AtomicU64::new(0),
            given: crate::lock::Lock::new(None),
            held: crate::lock::Lock::new(Vec::new()),
            finals: crate::lock::Lock::new(FxHashMap::default()),
            kept: crate::lock::Mx::new(Vec::new()),
            ids: crate::lock::Mx::new(FxHashMap::default()),
            ids_n: AtomicU64::new(0),
        }
    }
}

/// Whether the front stands at `node`: all before it is made, and what it
/// reads of the line is the first pass's last word.
pub(crate) fn at_front(eng: &Engine, node: &Arc<Node>) -> bool {
    eng.front.at.load(Ordering::SeqCst) == node.id.raw() + 1
        && !crate::sched::past_frontier(eng, node, eng.frontier.load(Ordering::SeqCst))
        // (the front goes past a node as soon as it asks: what one asked
        // left on the line may be wrong yet, and a run on it wasted)
        && final_before(eng, node)
}

/// `node`'s start asked for, at its first run of an evaluation; true where
/// it is to be claimed and so does not run now: it is kept, dirty and
/// uncounted, until the front reaches it (`walk`) or the line is quiet.
pub(crate) fn begin(eng: &Engine, threads: usize, node: &Arc<Node>) -> bool {
    if threads < 2 || !eng.front.on.load(Ordering::Acquire) || node.start_asked.swap(true, Ordering::AcqRel) {
        return false;
    }
    let at_front = || at_front(eng, node);
    // (placed or woken where the front has gone by: all before it has
    // committed, and nothing but a quiet point would check a start of it. The
    // guide's was the first pass's, too: a rest placed in the second stood
    // unsettled on one until the line was quiet, and each long run after it
    // waited for that, Grail's pictures 0.9 s)
    if at_front() || passed(eng, node) {
        return false;
    }
    // (a page's routine, where the guide has given up: once all before it is
    // asked, not on a page of pieces answered wrong and yet to be put right,
    // each of which had it run again, floats2col's for one page in twelve.
    // Held where the guide is right, Grail's pages waited for the text behind
    // its pictures, 23% of its build)
    if node.record().is_none()
        && eng.guide.gave_up.load(Ordering::SeqCst)
        && std::env::var_os("PHITEX_X4").is_none()
        && eng.op(node.op()).settles_at_quiet()
        && !eng.op(node.op()).works_at_frontier()
        && !eng.op(node.op()).final_only()
    {
        node.start_asked.store(false, Ordering::Release);
        return true;
    }
    if node.start.lock().is_none() {
        let guided = (node.start_again.swap(false, Ordering::SeqCst) || node.record().is_none())
            .then(|| crate::guide::start_for(eng, node.id))
            .flatten();
        let given = eng.front.given.read().clone();
        let mut start = guided.or_else(|| given.and_then(|g| g(eng, node.id, node.op(), &node.args())));
        if start.is_none() && node.record().is_none() {
            // (the guide has yet to come to it: asked again at its next
            // turn, and queued for one when the guide does, `guide::offer`)
            if crate::guide::may_come(eng, node.id) {
                node.start_asked.store(false, Ordering::Release);
                node.start_missed.store(true, Ordering::Release);
                if crate::guide::waits() {
                    return true;
                }
            }
            // (or it came since it was asked, and said it before it went on:
            // unasked, the node neither waited nor had its start, and ran on
            // what the text before it had not made yet; `the_text_waits_for_
            // its_guide`, 5 loops in 2000)
            start = crate::guide::start_for(eng, node.id);
        }
        let Some(s) = start else {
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
pub(crate) fn let_go(eng: &Engine, w: Option<&Worker>, n: &Arc<Node>) {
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
    n.on_start.load(Ordering::SeqCst) && n.start.lock().as_ref().is_some_and(|s| s.touches(eng, field))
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
        eng.front.asking.lock().push(n.id);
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

/// The nodes a start answered for `f`, a field the guide is wrong of, where the
/// line says otherwise now: each runs again on what the guide says of all else
/// and reads `f` of the line, waiting as any reader does for who defines it.
/// (Left to the front, each was refuted in its turn, and each time the text
/// after it and the pages it stood on ran again: floats2col's routines up to
/// 1723 times for 194 pages, over 213 in 133 builds of 160, mc 105528.)
pub(crate) fn recall(eng: &Engine, w: Option<&Worker>, f: Field) {
    let on: Vec<NodeId> = eng.front.began.lock().clone();
    let mut memo = crate::read::FoldMemo::new();
    for n in on.into_iter().filter_map(|n| eng.placed_node(n)) {
        let Some(s) = of(n) else { continue };
        if n.state() == State::Running {
            // (it asks the line for what it has read, and goes on on it)
            n.start_told.fetch_max(ASK, Ordering::SeqCst);
            continue;
        }
        let moved = n.run_record().is_some_and(|r| {
            (r.reads.iter()).any(|rd| {
                rd.kind().field() == Some(f) && s.answers(eng, n, &rd) && !crate::read::holds(eng, n, &rd, &mut memo)
            })
        });
        if moved {
            take_back(eng, w, n, f, true);
        }
    }
}

/// The guide has given up over `f`: every node a start answered for anything
/// runs again on none, those at work too (only those answered for `f` or for a
/// routine's field: floats2col over in 18 builds of 70, not 6, mc 105575). It
/// waits then for the routine before it as with no guide, a hole the page loop
/// stops at; left as it is, its wrong lines were on the pages made till the
/// text came to it, and those pages' routines ran again.
pub(crate) fn recall_all(eng: &Engine, w: Option<&Worker>, f: Field) {
    eng.front.redo.store(f.0.raw() + 1, Ordering::SeqCst);
    let on: Vec<NodeId> = eng.front.began.lock().clone();
    for n in on.into_iter().filter_map(|n| eng.placed_node(n)) {
        if !n.on_start.load(Ordering::SeqCst) {
            continue;
        }
        if n.state() == State::Running {
            n.start_told.store(REDO, Ordering::SeqCst);
            if n.state() == State::Running {
                // (its commit looks, `committed`)
                continue;
            }
            n.start_told.store(0, Ordering::SeqCst);
        }
        redo(eng, w, n, f);
    }
}

/// `n`, on its start, taken back ([`recall_all`]) where that answered it.
fn redo(eng: &Engine, w: Option<&Worker>, n: &Arc<Node>, f: Field) {
    let Some(s) = of(n) else { return };
    if (n.run_record()).is_some_and(|r| r.reads.iter().any(|rd| s.answers(eng, n, &rd))) {
        take_back(eng, w, n, f, false);
    }
}

/// Committed `n` off its start to run again, on a new one (`again`) or none.
fn take_back(eng: &Engine, w: Option<&Worker>, n: &Arc<Node>, f: Field, again: bool) {
    {
        let mut one = n.start.lock();
        if !n.on_start.load(Ordering::SeqCst) || n.state() != State::Clean {
            return;
        }
        *one = None;
        if again {
            n.start_again.store(true, Ordering::SeqCst);
            n.start_asked.store(false, Ordering::SeqCst);
        }
        n.on_start.store(false, Ordering::SeqCst);
        eng.front.asking.lock().push(n.id);
    }
    unknown(eng, n);
    crate::sched::mark_stale_now(eng, w, n, wake(eng, f));
}

/// What `n` made on its start is not to be had: it stands on the line till its
/// next run commits, and who reads there waits for that as for an edited
/// node's (`sched::hold_for`). (Read as it stood, floats2col's routines ran on
/// the boxes a piece took from the wrong list while it ran again beside them,
/// up to 45 ms, and ran again after it.)
fn unknown(eng: &Engine, n: &Node) {
    if std::env::var_os("PHITEX_X3").is_none() {
        crate::sched::mark_edited(eng, n);
    }
}

/// Whether the front stands past `n`.
pub(crate) fn passed(eng: &Engine, n: &Node) -> bool {
    front_node(eng).is_some_and(|f| f.pos_hint() > n.pos_hint())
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

/// [`Node::start_told`]: the run asks the line for what it has read, and
/// goes on, on its start still.
pub(crate) const ASK: u8 = 1;
/// The run asks the line for what it has read, and reads the line from there.
pub(crate) const HAND_OVER: u8 = 2;
/// The guide has given up ([`recall_all`]): the run ends, to be made again on
/// no start, where its own has answered it.
pub(crate) const REDO: u8 = 3;

/// `n`, on its start, has committed: checked now where it was told at work
/// and ended before it looked.
pub(crate) fn committed(eng: &Engine, w: &Worker, n: &Arc<Node>) {
    match n.start_told.swap(0, Ordering::SeqCst) {
        HAND_OVER => check(eng, Some(w), n),
        REDO => redo(eng, Some(w), n, given_up_over(eng)),
        _ => {}
    }
}

/// A run at work on its start, told to (`told`), asks the line for what it
/// has read (`reads`): refuted, or handed over to the line, its reads those
/// of any run from there (true).
pub(crate) fn ask_at_work(eng: &Engine, w: Option<&Worker>, n: &Arc<Node>, reads: &mut [ReadRec], told: u8) -> bool {
    let Some(s) = of(n) else { return true };
    let mut memo = crate::read::FoldMemo::new();
    if told == REDO {
        let f = given_up_over(eng);
        if !reads.iter().any(|rd| s.answers(eng, n, rd)) {
            return false;
        }
        {
            let mut one = n.start.lock();
            *one = None;
            n.on_start.store(false, Ordering::SeqCst);
            eng.front.asking.lock().push(n.id);
        }
        unknown(eng, n);
        crate::sched::mark_stale_now(eng, w, n, wake(eng, f));
        return true;
    }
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
        if told == HAND_OVER {
            rd.epoch = e;
        }
    }
    if bad.is_none() && told != HAND_OVER {
        return false;
    }
    {
        let _one = n.start.lock();
        n.on_start.store(false, Ordering::SeqCst);
        eng.front.asking.lock().push(n.id);
    }
    if let Some(f) = bad {
        eng.front.refuted.fetch_add(1, Ordering::Relaxed);
        unknown(eng, n);
        crate::guide::wrong(eng, w, f, None);
        crate::sched::mark_stale_now(eng, w, n, wake(eng, f));
    }
    true
}

/// The field the guide gave up over ([`recall_all`]).
fn given_up_over(eng: &Engine) -> Field {
    (eng.front.redo.load(Ordering::SeqCst).checked_sub(1)).map_or(eng.depth_field, |x| Field(ValueId::from_raw(x)))
}

/// Nothing but runs on their starts is at work (`at_work`, raw ids plus one)
/// and nothing else can begin, for `alone` now: the first of them on the line
/// is told. It stands past the settling layer's frontier, where the front
/// does not come, and the layer may be waiting for it: on a wrong start it
/// may go round for ever. Asked, a right one goes on and loses nothing; one
/// still alone after [`ENDLESS`] reads the line. (Only that a run ends rests
/// on this, no result: a start may be checked at any time.)
pub(crate) fn alone(eng: &Engine, at_work: impl Iterator<Item = u64>, alone: std::time::Duration) {
    if !eng.front.on.load(Ordering::Acquire) || alone < ALONE {
        return;
    }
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
        n.start_told
            .fetch_max(if alone < ENDLESS { ASK } else { HAND_OVER }, Ordering::SeqCst);
    }
}

/// How long a worker finds nothing to do before [`alone`] asks, and hands over.
const ALONE: std::time::Duration = std::time::Duration::from_millis(20);
const ENDLESS: std::time::Duration = std::time::Duration::from_secs(1);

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
        let first = early
            .iter()
            .copied()
            .min_by_key(|&id| eng.node(id).pos_hint())
            .filter(|&id| quiet || settled_before(eng, eng.node(id)));
        early.retain(|&id| Some(id) != first);
        fr.early_n.store(early.len(), Ordering::SeqCst);
        first
    };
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
    if !n.start_checked.load(Ordering::SeqCst) {
        return;
    }
    let stands = verify_reads(eng, w, n);
    // (unsettled until here, `unsettled`. One put back is another's to take
    // off its start at once: its flag is not touched here after)
    if stands.is_some() || !put_back(eng, n) {
        n.start_checked.store(false, Ordering::SeqCst);
    }
    if stands == Some(true) {
        eng.front.stood.fetch_add(1, Ordering::Relaxed);
    }
    // (a node the front stands at may wait for just this, `final_before`)
    if eng.front.stands.swap(false, Ordering::SeqCst) {
        advance(eng, Some(w));
    } else {
        ask_again(eng, w, false);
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

fn verify_reads(eng: &Engine, w: &Worker, n: &Arc<Node>) -> Option<bool> {
    let (Some(s), Some(r)) = (n.start.lock().clone(), n.run_record()) else {
        return Some(false);
    };
    if n.state() != State::Clean {
        return Some(false);
    }
    let mut memo = crate::node::HoldMemo::default();
    let moved = r.scope_moved(eng);
    let bad = r.reads.iter().find(|rd| {
        rd.kind().field().is_some_and(|f| s.touches(eng, f))
            && (!r.read_holds(eng, n, rd, moved, &mut memo) || !crate::commit::witnessed(eng, n, &r, rd))
    });
    if let Some(rd) = bad {
        if !settled_before(eng, n) && eng.front.decide.load(Ordering::SeqCst) != n.id.raw() + 1 {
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
        unknown(eng, n);
        crate::guide::wrong(eng, Some(w), f, None);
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
            // (one at work on its start goes on until the text before it is
            // settled: `verify` looks here again then)
            if !past && stops && n.on_start.load(Ordering::SeqCst) && !final_before(eng, n) {
                return;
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
                let_go(eng, Some(w), n);
            }
        }
    }
}

/// The evaluation's end: no start outlives it.
pub(crate) fn end(eng: &Engine) {
    if eng.front.on.load(Ordering::Acquire) {
        report_failed(eng);
        leave(eng);
    }
    // (`PHITEX_END_CHECK=1`, a check: every read of every clean node asked
    // again, `Engine::unheld`)
    if std::env::var_os("PHITEX_END_CHECK").is_some() {
        for l in eng.unheld() {
            eprintln!("end-check: {l}");
        }
        eprintln!("end-checked");
    }
}

/// The line is quiet and about to publish what the loop-back reads: a guide's
/// starts were the first pass's, and the engine goes on as with none. (Every
/// later pass asks only what moved, on the last pass's state; kept, the
/// starts' own rules, the page loop's guesses among them, slowed Grail's
/// later passes by more than the first had gained.)
pub(crate) fn first_pass_done(eng: &Engine) {
    if eng.front.on.load(Ordering::Acquire) && eng.guide.trail.read().is_some() {
        leave(eng);
    }
}

/// Every start checked, nothing at work: none is used from here on.
fn leave(eng: &Engine) {
    eng.front.on.store(false, Ordering::Release);
    eng.guide.clear();
    eng.front.at.store(0, Ordering::Release);
    eng.front.quiet_at.store(0, Ordering::Release);
    eng.front.commits.store(0, Ordering::Release);
    eng.front.began.lock().clear();
    eng.front.asking.lock().clear();
    eng.front.early.lock().clear();
    eng.front.early_n.store(0, Ordering::Release);
    eng.front.decide.store(0, Ordering::Release);
    eng.front.stands.store(false, Ordering::Release);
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
            n.guess_missed.store(0, Ordering::Release);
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
