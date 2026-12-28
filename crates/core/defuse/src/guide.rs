//! A client's run that gives nodes their starts while the evaluation goes
//! on ([`Engine::set_guide`]; docs/spec-skeleton.md part A,
//! docs/spec-settled-checks.md). One worker takes it once every node before
//! `base` has committed; it goes through the text ahead of the others and
//! says, piece by piece, what each field holds there ([`GuideCx::piece`]).
//! A node that has not committed by then runs on that; one that has is left
//! alone. Nobody waits for it: it is no node, holds no count of the
//! outstanding ones, and stops when the evaluation is done with it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};

use crate::api::NodeId;
use crate::engine::Engine;
use crate::lock::Lock;
use crate::node::State;
use crate::sched::Worker;
use crate::start::Start;
use crate::values::{Field, FxHashMap, ValueId};

const SHARDS: usize = 64;

/// One field's values along the text, each from the piece it holds at on.
type Line = Vec<(u32, Option<ValueId>)>;

/// What a node reads otherwise than the trail has it at its place.
pub(crate) type Over = FxHashMap<Field, Option<ValueId>>;

/// Where a node placed on the way begins.
pub enum PlaceOf {
    /// At the place of this name (the client's, [`GuideCx::place`]).
    Key(ValueId),
    /// Where its parent does: what it reads, it reads there
    /// (`Ctx::read_before_placer`).
    Parent,
}

/// Where a node placed on the way begins, as the client says.
type PlaceKey = Box<dyn Fn(&Engine, NodeId) -> Option<PlaceOf> + Send + Sync>;

/// Whether what the guide says of a field is used.
type MayTell = Box<dyn Fn(&Engine, Field) -> bool + Send + Sync>;

/// What a guide has said: each field's value from piece to piece. Written
/// by the guide alone, read by every worker; a piece's part of it does not
/// change once the piece is given out.
pub(crate) struct Trail {
    base: NodeId,
    shards: Vec<Lock<FxHashMap<Field, Line>>>,
    /// The pieces' nodes, by their number.
    at: FxHashMap<NodeId, u32>,
    nodes: Vec<NodeId>,
    /// Where on the trail each begins, plus one (0: the guide has not come
    /// there).
    begun: Vec<AtomicU32>,
    /// How often the guide has said something.
    seq: AtomicU32,
    /// Where nodes placed on the way may begin, by the client's key for
    /// the place, with what is otherwise for them there.
    places: Lock<FxHashMap<ValueId, (u32, Arc<Over>)>>,
    /// The nodes that asked for a place it had not come to, told when it
    /// does.
    asked: Lock<FxHashMap<ValueId, Vec<NodeId>>>,
    /// The piece it is in, plus one (0: none yet): it names no more places of
    /// those before.
    came: AtomicU32,
    /// The nodes that wait for it ([`waits`]).
    waiting: crate::lock::Mx<Waiting>,
    /// The key of the place where a node placed on the way begins.
    key: PlaceKey,
    /// The pieces it came to that it says one before them takes.
    claimed: Lock<crate::values::FxHashSet<u32>>,
    /// Whether a field may be answered.
    may: MayTell,
    /// The fields it was wrong of ([`wrong`]), each with how many were before
    /// it; how many. No start made since answers for one; those made before do
    /// still, or what they answered would be asked of the line no more.
    wrong: Lock<FxHashMap<Field, u32>>,
    wrong_n: AtomicU32,
    /// Those of them whose readers were called back ([`crate::start::recall`]).
    recalled: crate::lock::Mx<crate::values::FxHashSet<Field>>,
    /// How many starts it was wrong of a field in that no routine defines.
    wrong_of: crate::lock::Mx<FxHashMap<Field, u64>>,
}

/// The nodes that wait for the guide, by the piece they are of. While it runs
/// each is one of the outstanding: the line is not quiet (which ends the
/// guide) while there is one only it can let go; before, and once it has
/// ended, none is.
#[derive(Default)]
struct Waiting {
    nodes: Vec<(u32, NodeId)>,
    counted: bool,
}

impl Trail {
    fn shard(&self, f: Field) -> &Lock<FxHashMap<Field, Line>> {
        let h = f.0.raw().wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 32;
        &self.shards[usize::try_from(h).unwrap_or(0) % SHARDS]
    }

    fn put(&self, f: Field, k: u32, x: Option<ValueId>) {
        let mut m = self.shard(f).write();
        let l = m.entry(f).or_default();
        match l.last_mut() {
            Some(e) if e.0 == k => e.1 = x,
            Some(e) if e.1 == x => {}
            _ => l.push((k, x)),
        }
    }

    /// Whether a start of this trail made when `struck` fields were struck off
    /// answers reads of `f`. Never the
    /// scope depth: what a run closes is filed at its commit, before its
    /// start is checked, and the walks of a change of brackets take the
    /// brackets on the line to fit one another. A piece that closed, on a
    /// guess, a scope the line had not open left readers after it that no
    /// change asked again (amsldoc at -j8, 8 builds of 12 wrong).
    pub(crate) fn has(&self, eng: &Engine, f: Field, struck: u32) -> bool {
        f != eng.depth_field
            && (self.may)(eng, f)
            && !(struck != 0 && self.wrong.read().get(&f).is_some_and(|&n| n < struck))
    }

    /// How many fields it was wrong of so far ([`Trail::has`]'s `struck`).
    pub(crate) fn struck(&self) -> u32 {
        self.wrong_n.load(Ordering::Acquire)
    }

    /// `f` where piece `k` begins, if it answers for `f` ([`Trail::has`]).
    pub(crate) fn get(&self, eng: &Engine, f: Field, k: u32, struck: u32) -> Option<Option<ValueId>> {
        self.has(eng, f, struck).then(|| self.said(eng, f, k)).flatten()
    }

    /// `f` where piece `k` begins: as the guide said, else as it stands
    /// before the guide's own beginning, which nothing the guide ran
    /// changed.
    fn said(&self, eng: &Engine, f: Field, k: u32) -> Option<Option<ValueId>> {
        if let Some(l) = self.shard(f).read().get(&f) {
            let i = l.partition_point(|e| e.0 <= k);
            if let Some(e) = i.checked_sub(1).and_then(|i| l.get(i)) {
                return Some(e.1);
            }
        }
        crate::read::reaching_at(eng, f, self.base, false).map(|r| r.value)
    }

    pub(crate) fn roots(&self, keep: &mut dyn FnMut(ValueId)) {
        for (&k, (_, o)) in self.places.read().iter() {
            keep(k);
            for (f, x) in o.iter() {
                keep(f.0);
                x.iter().for_each(|&x| keep(x));
            }
        }
        self.asked.read().keys().for_each(|&k| keep(k));
        for s in &self.shards {
            for (f, l) in s.read().iter() {
                keep(f.0);
                l.iter().filter_map(|e| e.1).for_each(&mut *keep);
            }
        }
    }
}

/// The client's run: called once, on one worker.
pub type GuideRun = dyn Fn(&GuideCx<'_>) + Send + Sync;

const NONE: u8 = 0;
const WAITS: u8 = 1;
const READY: u8 = 2;
const RUNS: u8 = 3;
const DONE: u8 = 4;

/// The evaluation's guide, if any.
pub(crate) struct Guide {
    state: AtomicU8,
    base: AtomicU64,
    run: Lock<Option<Arc<GuideRun>>>,
    pub(crate) trail: Lock<Option<Arc<Trail>>>,
    /// Pieces given out in time (their node had not committed) and late.
    pub(crate) timely: AtomicU64,
    pub(crate) late: AtomicU64,
    /// Those run again on what it says.
    pub(crate) again: AtomicU64,
    /// Nodes placed on the way that began on one.
    pub(crate) placed: AtomicU64,
    /// Those asked for where it had said nothing.
    pub(crate) astray: AtomicU64,
    /// It was wrong too often ([`wrong`]): it gives no more starts.
    pub(crate) gave_up: AtomicBool,
    /// It ended with nothing said: the evaluation goes on as with none.
    pub(crate) silent: AtomicBool,
    /// When it began and ended, the evaluation's clock.
    pub(crate) began: AtomicU64,
    pub(crate) ended: AtomicU64,
}

impl Guide {
    pub(crate) fn new() -> Guide {
        Guide {
            state: AtomicU8::new(NONE),
            base: AtomicU64::new(0),
            run: Lock::new(None),
            trail: Lock::new(None),
            timely: AtomicU64::new(0),
            late: AtomicU64::new(0),
            again: AtomicU64::new(0),
            placed: AtomicU64::new(0),
            astray: AtomicU64::new(0),
            silent: AtomicBool::new(false),
            gave_up: AtomicBool::new(false),
            began: AtomicU64::new(0),
            ended: AtomicU64::new(0),
        }
    }

    /// Whether a worker should take it now.
    pub(crate) fn ready(&self) -> bool {
        self.state.load(Ordering::Acquire) == READY
    }

    /// The front stands at node `n`: true where that lets the guide go.
    pub(crate) fn reached(&self, n: NodeId) -> bool {
        self.base.load(Ordering::Relaxed) == n.raw() + 1
            && self
                .state
                .compare_exchange(WAITS, READY, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
    }

    /// No more of it is wanted.
    pub(crate) fn enough(&self) {
        let _ = self.state.fetch_max(DONE, Ordering::AcqRel);
    }

    pub(crate) fn clear(&self) {
        self.state.store(NONE, Ordering::Release);
        self.silent.store(false, Ordering::Release);
        self.gave_up.store(false, Ordering::Release);
        *self.run.write() = None;
        *self.trail.write() = None;
    }
}

struct Nothing;

impl crate::skel::Lookup for Nothing {
    fn get(&self, _: Field) -> Option<Option<ValueId>> {
        None
    }
    fn depth(&self) -> u32 {
        0
    }
}

/// What a guide works with.
pub struct GuideCx<'a> {
    pub eng: &'a Engine,
    w: &'a Worker,
    trail: Arc<Trail>,
}

impl GuideCx<'_> {
    /// Whether the evaluation is done with it.
    #[must_use]
    pub fn stop(&self) -> bool {
        self.eng.guide.state.load(Ordering::Relaxed) != RUNS
            || self.w.shared.stop.load(Ordering::Relaxed)
            || self.w.shared.collect_wanted.load(Ordering::Relaxed)
    }

    /// The node its run stands before at first.
    #[must_use]
    pub fn base(&self) -> NodeId {
        self.trail.base
    }

    /// `f` run in the context of that node, on the state before it, nothing
    /// of it committed; it ends once [`GuideCx::stop`] is true.
    pub fn with_ctx<'x, T>(&'x self, f: impl FnOnce(&mut crate::ctx::Ctx<'x>) -> T) -> T {
        self.eng.skel_with(self.trail.base, std::rc::Rc::new(Nothing), || {
            let mut cx = crate::ctx::Ctx::new(self.eng, None, self.eng.node(self.trail.base));
            cx.guide = Some(self);
            f(&mut cx)
        })
    }

    /// Where piece `k` begins `defs` are the changes since it said something
    /// before.
    pub fn piece(&self, k: u32, defs: &[(Field, Option<ValueId>)]) {
        let at = self.say(defs.iter().copied());
        self.out(k, at);
    }

    /// At the place `key` names `defs` are the changes since it said
    /// something before; a node that begins there reads `over` otherwise.
    pub fn place(
        &self,
        key: ValueId,
        defs: &[(Field, Option<ValueId>)],
        over: impl IntoIterator<Item = (Field, Option<ValueId>)>,
    ) {
        let at = self.say(defs.iter().copied());
        let over = over.into_iter().collect();
        if crate::obs::enabled() && std::env::var_os("PHITEX_STANDS_TRACE").is_some() {
            elog!("place: {}", self.eng.values().render(key));
        }
        self.trail.places.write().insert(key, (at, Arc::new(over)));
        // (`start_for` looks at the places again once it has listed a node)
        let ns = self.trail.asked.write().remove(&key).unwrap_or_default();
        for n in ns {
            offer(self.eng, self.w, n);
        }
    }

    fn say(&self, defs: impl Iterator<Item = (Field, Option<ValueId>)>) -> u32 {
        let at = self.trail.seq.load(Ordering::Relaxed) + 1;
        for (f, x) in defs {
            self.trail.put(f, at, x);
        }
        self.trail.seq.store(at, Ordering::Release);
        at
    }

    /// Piece `k` is taken by one before it.
    pub fn claimed(&self, k: u32) {
        self.trail.claimed.write().insert(k);
        self.out(k, self.trail.seq.load(Ordering::Relaxed));
    }

    fn out(&self, k: u32, at: u32) {
        let i = usize::try_from(k).unwrap_or(usize::MAX);
        if let (Some(b), Some(&n)) = (self.trail.begun.get(i), self.trail.nodes.get(i)) {
            b.store(at + 1, Ordering::Release);
            if crate::sched::run_log() {
                elog!(
                    "guide-piece: {k} node {} t {}",
                    n.raw(),
                    crate::sched::log_clock(std::time::Instant::now())
                );
            }
            offer(self.eng, self.w, n);
            // (what waits in a piece it has left, at a place it did not name)
            self.trail.came.fetch_max(k + 1, Ordering::SeqCst);
            pass(self.eng, self.w, &self.trail, k);
            // (and those of its placements that read where it does)
            let kids = self.eng.placed_node(n).and_then(|n| n.record());
            for &c in kids.iter().flat_map(|r| r.placed.iter()) {
                if self.eng.placed_node(c).is_some() && matches!((self.trail.key)(self.eng, c), Some(PlaceOf::Parent)) {
                    offer(self.eng, self.w, c);
                }
            }
        }
    }
}

/// A start for node `n` is there: one that asked for it and was put off is
/// queued again.
fn offer(eng: &Engine, w: &Worker, n: NodeId) {
    let Some(n) = eng.placed_node(n) else { return };
    let g = &eng.guide;
    // (one taken by a claim, passed by the front or with the front at it: it
    // stands on what is there. One at work with the front at it was asked
    // again as the guide came to it, and ran twice on the same; what moved
    // under it since it began, its commit sees)
    if matches!(n.state(), State::Inert | State::RunningInert | State::Gone)
        || crate::start::passed(eng, n)
        || n.state() == State::Running && crate::start::at_front(eng, n)
        || n.on_start.load(Ordering::SeqCst)
    {
        g.late.fetch_add(1, Ordering::Relaxed);
        return;
    }
    if n.record().is_none() && n.start_kept.load(Ordering::SeqCst) {
        g.timely.fetch_add(1, Ordering::Relaxed);
        n.start_missed.store(false, Ordering::Release);
        crate::start::let_go(eng, Some(w), n);
        return;
    }
    if n.record().is_none() && n.state() != State::Running {
        g.timely.fetch_add(1, Ordering::Relaxed);
        if n.start_missed.swap(false, Ordering::AcqRel) && n.state() == State::Dirty {
            crate::sched::requeue(eng, Some(w), n);
        }
        return;
    }
    // (one that ran before the text before it had: run again on this, once,
    // where what it read is not what this says, `Ctx::last_run_stands`,
    // not at each commit before it)
    g.again.fetch_add(1, Ordering::Relaxed);
    n.start_again.store(true, Ordering::SeqCst);
    n.start_asked.store(false, Ordering::SeqCst);
    if n.state() == State::Dirty {
        crate::sched::requeue(eng, Some(w), n);
    } else {
        crate::sched::mark_stale_now(eng, Some(w), n, crate::start::wake(eng, eng.depth_field));
    }
}

/// The start the guide has for `n`, if it has come there.
pub(crate) fn start_for(eng: &Engine, n: NodeId) -> Option<Arc<Start>> {
    start_of(eng, n, n)
}

/// [`start_for`] of `n`, for `who` (itself, or one that reads where it does).
fn start_of(eng: &Engine, n: NodeId, who: NodeId) -> Option<Arc<Start>> {
    if eng.guide.gave_up.load(Ordering::SeqCst) {
        return None;
    }
    let t = eng.guide.trail.read().clone()?;
    let Some(&k) = t.at.get(&n) else {
        let key = match (t.key)(eng, n)? {
            PlaceOf::Key(key) => key,
            PlaceOf::Parent => return start_of(eng, eng.node(n).parent?, who).filter(|s| !s.is_claimed()),
        };
        let mut place = t.places.read().get(&key).cloned();
        if place.is_none() && eng.guide.state.load(Ordering::Acquire) != DONE {
            t.asked.write().entry(key).or_default().push(who);
            // (told between the two: `GuideCx::place`)
            place = t.places.read().get(&key).cloned();
        }
        let Some((at, over)) = place else {
            eng.guide.astray.fetch_add(1, Ordering::Relaxed);
            if crate::obs::enabled() && std::env::var_os("PHITEX_STANDS_TRACE").is_some() {
                let i = eng.node(n);
                elog!(
                    "astray: node {} ({}) parent {:?} guide {} at {}",
                    n.raw(),
                    eng.op(i.op()).name(),
                    i.parent.map(NodeId::raw),
                    eng.guide.state.load(Ordering::Relaxed),
                    eng.values().render(key)
                );
            }
            return None;
        };
        eng.guide.placed.fetch_add(1, Ordering::Relaxed);
        return Some(Arc::new(Start::on_trail(t, at, Some(over))));
    };
    let at = t.begun[usize::try_from(k).ok()?]
        .load(Ordering::Acquire)
        .checked_sub(1)?;
    if t.claimed.read().contains(&k) {
        return Some(Arc::new(Start::claimed()));
    }
    Some(Arc::new(Start::on_trail(t, at, None)))
}

/// (`PHITEX_GUIDE_WAIT=0`, a measure: no) Whether a node the guide has yet to
/// come to waits for it.
pub(crate) fn waits() -> bool {
    static F: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *F.get_or_init(|| std::env::var_os("PHITEX_GUIDE_WAIT").is_none_or(|v| v != "0"))
}

/// What the guide said of `f` was not so where a node began (`by` `None`), or
/// after a routine (its operation's name): no start answers for `f` from here
/// on. (floats2col's float macros read and extend the lists its routine takes
/// from, which the guide does not run: a quarter of the starts were wrong, each
/// found once the text before it stood, and the routines ran 1000 to 2800 times
/// for 194 pages; 196 to 211 so, mc 105263.) A field no routine defines is the
/// guide's to say still, wrong once as it was (every paragraph of amsldoc reads
/// `\parindent` and `\leftskip`, wrong at one place), until it was wrong of it
/// in one start of [`WRONG_SHARE`]: what the text makes of a routine's lists,
/// floats2col's `\@currbox`, in one of eight.
pub(crate) fn wrong(eng: &Engine, w: Option<&Worker>, f: Field, by: Option<&str>) {
    let trail = eng.guide.trail.read();
    let mut up = false;
    if by.is_none() {
        let Some(t) = trail.as_ref() else { return };
        let n = {
            let mut m = t.wrong_of.lock();
            let n = m.entry(f).or_default();
            *n += 1;
            *n
        };
        let checked = eng.front.stood.load(Ordering::Relaxed) + eng.front.refuted.load(Ordering::Relaxed);
        up = n >= 3 && n * WRONG_SHARE >= checked;
        if !up && !eng.settle_marked(f) {
            return;
        }
    }
    let Some(t) = trail.as_ref() else { return };
    {
        let mut m = t.wrong.write();
        let n = t.wrong_n.load(Ordering::Relaxed);
        if let std::collections::hash_map::Entry::Vacant(e) = m.entry(f) {
            e.insert(n);
            t.wrong_n.store(n + 1, Ordering::Release);
        } else if by.is_some() {
            return;
        }
    }
    // (the text rests on what a routine makes of it: those answered before,
    // too, not one by one as the front comes to each)
    if up {
        // (and no guide that leaves the routines out is of use to it: the
        // text goes on as with none)
        if !eng.guide.gave_up.swap(true, Ordering::SeqCst) {
            eng.guide.enough();
            eng.guide.silent.store(true, Ordering::SeqCst);
            if crate::obs::enabled() && std::env::var_os("PHITEX_STANDS_TRACE").is_some() {
                elog!("guide-gave-up: {}", eng.values.render(f.0));
            }
            crate::start::recall_all(eng, w, f);
        }
    } else if by.is_none() && t.recalled.lock().insert(f) {
        crate::start::recall(eng, w, f);
    }
    // (`PHITEX_STANDS_TRACE`, profile: the fields it answers no more)
    if crate::obs::enabled() && std::env::var_os("PHITEX_STANDS_TRACE").is_some() {
        elog!("guide-wrong: {} by {}", eng.values.render(f.0), by.unwrap_or("a start"));
    }
}

/// The guide may be wrong of a field no routine defines in fewer than one start
/// of so many ([`wrong`]).
const WRONG_SHARE: u64 = 16;

/// The definitions of a node of the settling layer, which the guide does not
/// run: a field it leaves otherwise than the guide has it there is not the
/// guide's to say, unless it leaves it as it found it (LaTeX's routine keeps
/// `\if@newlist`, which every paragraph reads, and gives it back).
pub(crate) fn defined(
    eng: &Engine,
    n: &crate::node::Node,
    defs: &[crate::node::DefRec],
    reads: &[crate::node::ReadRec],
) {
    let Some(t) = eng.guide.trail.read().clone() else {
        return;
    };
    let at = n.pos_hint();
    let k = t
        .nodes
        .partition_point(|&x| eng.placed_node(x).is_none_or(|x| x.pos_hint() < at));
    let k = t.begun.get(k).map_or(0, |b| b.load(Ordering::Acquire));
    let k = k.checked_sub(1).unwrap_or_else(|| t.seq.load(Ordering::Acquire));
    for d in defs {
        let kept = || {
            reads
                .iter()
                .any(|r| r.kind().field() == Some(d.f) && r.seen() == Some(d.value))
        };
        if t.has(eng, d.f, t.struck()) && (d.rel.is_some() || t.said(eng, d.f, k) != Some(Some(d.value)) && !kept()) {
            wrong(eng, None, d.f, Some(eng.op(n.op()).name()));
        }
    }
}

/// The piece `n` is of: itself, or the one its placers lead to.
fn piece_of(eng: &Engine, t: &Trail, n: NodeId) -> Option<u32> {
    let mut up = n;
    loop {
        if let Some(&k) = t.at.get(&up) {
            return Some(k);
        }
        up = eng.placed_node(up)?.parent?;
    }
}

/// The piece `n` is of, where the guide has yet to come to its beginning.
fn to_come(eng: &Engine, t: &Trail, n: NodeId) -> Option<u32> {
    if eng.guide.state.load(Ordering::SeqCst) == DONE {
        return None;
    }
    let k = piece_of(eng, t, n)?;
    let came = t.came.load(Ordering::SeqCst);
    if n == t.nodes[usize::try_from(k).ok()?] {
        return (k >= came).then_some(k);
    }
    // (in the piece it is in, or one after)
    (k + 1 >= came && (t.key)(eng, n).is_some()).then_some(k)
}

/// Whether `n` is one the guide may still come to.
pub(crate) fn may_come(eng: &Engine, n: NodeId) -> bool {
    let t = eng.guide.trail.read().clone();
    t.is_some_and(|t| to_come(eng, &t, n).is_some())
}

/// Node `n`, kept (`start::keep`) for what the guide will say of it, is
/// listed: let go as the guide says it, leaves its piece or ends, or as the
/// front comes to it, whichever is first. Run before, it runs on what the
/// text before it has not made yet, and again.
pub(crate) fn listed(eng: &Engine, w: &Worker, n: &Arc<crate::node::Node>) {
    let Some(t) = eng.guide.trail.read().clone() else {
        crate::start::let_go(eng, Some(w), n);
        return;
    };
    let k = piece_of(eng, &t, n.id).unwrap_or(0);
    {
        let mut l = t.waiting.lock();
        if eng.guide.state.load(Ordering::SeqCst) != DONE {
            l.nodes.push((k, n.id));
            if l.counted {
                w.shared.outstanding.fetch_add(1, Ordering::SeqCst);
            }
        }
    }
    // (listed and then looked at: the guide says and then looks at the list)
    std::sync::atomic::fence(Ordering::SeqCst);
    let said = if t.at.contains_key(&n.id) {
        t.begun[usize::try_from(k).unwrap_or(0)].load(Ordering::SeqCst) != 0
    } else {
        match (t.key)(eng, n.id) {
            Some(PlaceOf::Key(key)) => t.places.read().contains_key(&key),
            Some(PlaceOf::Parent) => n.parent.is_some_and(|p| start_of(eng, p, p).is_some()),
            None => true,
        }
    };
    if said || to_come(eng, &t, n.id).is_none() {
        crate::start::let_go(eng, Some(w), n);
    }
}

/// Lets go the nodes that wait in the pieces before `k` (`u32::MAX`: all, the
/// guide having ended).
fn pass(eng: &Engine, w: &Worker, t: &Trail, k: u32) {
    let (go, counted) = {
        let mut l = t.waiting.lock();
        let (go, keep): (Vec<_>, Vec<_>) = l.nodes.drain(..).partition(|x| x.0 < k || k == u32::MAX);
        l.nodes = keep;
        let counted = l.counted;
        l.counted &= k != u32::MAX;
        (go, counted)
    };
    for (_, n) in go {
        if let Some(n) = eng.placed_node(n) {
            crate::start::let_go(eng, Some(w), n);
        }
        // (after it is queued: the line is not quiet between the two)
        if counted {
            w.shared.done_one();
        }
    }
}

/// Runs the guide on `w` if it is ready and no other has taken it.
pub(crate) fn take(eng: &Engine, w: &Worker) -> bool {
    let g = &eng.guide;
    if !g.ready()
        || g.state
            .compare_exchange(READY, RUNS, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
    {
        return false;
    }
    let (Some(run), Some(trail)) = (g.run.read().clone(), g.trail.read().clone()) else {
        g.enough();
        return false;
    };
    g.began.store(eng.now_ns(), Ordering::Relaxed);
    // (as one that has nothing to do: what is let go only when every
    // worker is idle does not wait for it)
    w.shared.aside.fetch_add(1, Ordering::SeqCst);
    let t = trail.clone();
    {
        let mut l = t.waiting.lock();
        l.counted = true;
        w.shared.outstanding.fetch_add(l.nodes.len(), Ordering::SeqCst);
    }
    let cx = GuideCx { eng, w, trail };
    // (a panic of it is the end of its help, nothing more)
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&cx)));
    crate::skel::off();
    w.shared.aside.fetch_sub(1, Ordering::SeqCst);
    g.ended.store(eng.now_ns(), Ordering::Relaxed);
    g.silent.store(
        t.seq.load(Ordering::Relaxed) == 0 || g.gave_up.load(Ordering::SeqCst),
        Ordering::Release,
    );
    g.enough();
    pass(eng, w, &t, u32::MAX);
    true
}

impl Engine {
    /// The next evaluation has a guide, on more than one thread: `run` goes
    /// through `pieces` (their nodes, in order, the first where it begins)
    /// ahead of their runs. `may`: whether what it says of a field is to be
    /// used; no field a run's brackets rest on. `key`: a name for where a node placed on the way begins.
    pub fn set_guide(&self, pieces: &[NodeId], may: MayTell, key: PlaceKey, run: Box<GuideRun>) {
        let Some(&base) = pieces.first() else { return };
        let g = &self.guide;
        let at = (0u32..).zip(pieces).map(|(k, &n)| (n, k)).collect();
        *g.trail.write() = Some(Arc::new(Trail {
            base,
            shards: (0..SHARDS).map(|_| Lock::new(FxHashMap::default())).collect(),
            at,
            nodes: pieces.to_vec(),
            begun: pieces.iter().map(|_| AtomicU32::new(0)).collect(),
            seq: AtomicU32::new(0),
            places: Lock::new(FxHashMap::default()),
            asked: Lock::new(FxHashMap::default()),
            came: AtomicU32::new(0),
            waiting: crate::lock::Mx::new(Waiting::default()),
            key,
            claimed: Lock::new(crate::values::FxHashSet::default()),
            may,
            wrong: Lock::new(FxHashMap::default()),
            wrong_n: AtomicU32::new(0),
            recalled: crate::lock::Mx::new(crate::values::FxHashSet::default()),
            wrong_of: crate::lock::Mx::new(FxHashMap::default()),
        }));
        *g.run.write() = Some(Arc::from(run));
        for c in [&g.timely, &g.late, &g.again, &g.placed, &g.astray, &g.began, &g.ended] {
            c.store(0, Ordering::Relaxed);
        }
        g.silent.store(false, Ordering::Release);
        g.gave_up.store(false, Ordering::Release);
        g.base.store(base.raw() + 1, Ordering::Relaxed);
        g.state.store(WAITS, Ordering::Release);
        self.front.on.store(true, Ordering::Release);
    }

    /// The pieces the last guide came to in time, those run again on what it
    /// said and those it was too late for, and its run in
    /// ms, from when.
    #[must_use]
    pub fn guided(&self) -> ([u64; 5], f64, f64) {
        let g = &self.guide;
        let t = |c: &AtomicU64| c.load(Ordering::Relaxed);
        #[allow(clippy::cast_precision_loss)]
        let ms = |n: u64| n as f64 / 1e6;
        (
            [t(&g.timely), t(&g.again), t(&g.late), t(&g.placed), t(&g.astray)],
            ms(t(&g.ended).saturating_sub(t(&g.began))),
            ms(t(&g.began)),
        )
    }
}
