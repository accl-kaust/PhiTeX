//! What a run sees and does.
//!
//! Every read is answered from what is committed now and recorded with its
//! answer; a definition, contribution or placement is kept in the product
//! until the commit. A `Ctx` holds no lock between calls.

use std::sync::Arc;

use crate::api::{At, Cause, Effect, FieldAt, Locality, MayDefine, NodeId, OpId, PathId, Rel, Step, Stop};
use crate::engine::Engine;
use crate::node::{Anchor, DefRec, Node, Placement, Product, ReadKind, ReadRec, RunRecord, State};
use crate::order::Pos;
use crate::read::Reaching;
use crate::read::{self, SITE, next_value, pos_of, reaching_at, through};
use crate::sched::Worker;
use crate::values::{Field, FxHashMap, ValueId, Values};

/// A handle on a value read through a path, extended step by step
/// (`Ctx::at`) and read at a step (`Ctx::get`): the run depends only on
/// what it took.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct View(u32);

pub(crate) struct ViewRec {
    pub(crate) kind: ReadKind,
    pub(crate) path: PathId,
    /// The value under the path when the view was made.
    pub(crate) value: Option<ValueId>,
    /// Its field's change count before the view was made.
    pub(crate) epoch: u64,
}

pub struct Ctx<'a> {
    pub(crate) eng: &'a Engine,
    pub(crate) worker: Option<&'a Worker>,
    pub(crate) me: &'a Arc<Node>,
    pub(crate) args: Arc<[ValueId]>,
    pub(crate) product: Product,
    pub(crate) views: Vec<ViewRec>,
    /// Its last record, for `placed_output`.
    pub(crate) last: Option<Arc<RunRecord>>,
    /// The start state it reads from ([`crate::start`]), and whether the
    /// definition last looked up ([`Ctx::reach`]) is the start's.
    pub(crate) start: Option<Arc<crate::start::Start>>,
    from_start: bool,
    /// I am a guide's run ([`crate::guide`]).
    pub(crate) guide: Option<&'a crate::guide::GuideCx<'a>>,
    /// My start named a node not on the line yet ([`Ctx::there`]): what I
    /// make is dropped, and I run again on the line.
    pub(crate) lost: std::cell::Cell<bool>,
    /// The change count the read in hand loaded ([`ReadRec::epoch`]).
    pub(crate) ep: u64,
    /// The last sibling `following` found, to go on from.
    pub(crate) follow_at: Option<(usize, NodeId)>,
    /// What `read` answered in this run, by field: a field read again is
    /// answered from here, with no second lookup and no second record.
    pub(crate) seen: FxHashMap<Field, Option<ValueId>>,
    /// Where the last `next_contribution` that found none stopped.
    pub(crate) stop_at: Option<NodeId>,
    /// Why this run was asked for, as it began (`woken_by`): a cause a
    /// re-ask stores while it runs is the next run's.
    pub(crate) woke: Option<Cause>,
    /// My wake was more than one cause (`Node::woke_merged`, taken).
    woke_merged: bool,
    /// My last run's placements by operation and arguments, made on the
    /// first `placed_output_or`.
    placed_keys: Option<PlacedKeys>,
    /// Why the run said it is stuck (`Ctx::stuck`).
    pub(crate) stuck: Option<String>,
    /// The node whose commit the run stopped to wait for (`Ctx::read`
    /// on its prediction at depth 0).
    pub(crate) wait_on: Option<NodeId>,
    /// The node waited on is asked to run (`Ctx::ask_placed`).
    pub(crate) ask: bool,
    /// Which rule set `wait_on`, for the run log (`PHITEX_RUN_LOG`).
    pub(crate) wait_why: &'static str,
    /// The stop for `wait_on` gives my worker to that node
    /// (`Ctx::yield_to_prefix`): I am queued again once it is taken to
    /// run (`sched::park_yielder`).
    pub(crate) yielded: bool,
    /// The stop for `wait_on` is a wait, the run having done nothing
    /// ([`Ctx::wait_for_definer`]).
    pub(crate) waits_only: bool,
    /// The run stopped at a read past the settling layer's frontier
    /// (`Ctx::set_frontier`): it runs again once the frontier passes it.
    pub(crate) wait_frontier: bool,
    /// This run's distance past the frontier is noted (`Node::ahead`).
    pub(crate) ahead_noted: bool,
    /// Its reads of the settling layer's fields past the frontier are not
    /// held (`Node::frontier_pass`, taken as the run begins).
    pub(crate) frontier_pass: bool,
    /// The stop at the frontier is the speculation window's, not a read
    /// of the layer's (`Node::held_window`).
    pub(crate) wait_window: bool,
    /// The holes before me that may define what I read, found at my
    /// run's first read before its first command
    /// ([`Ctx::wait_for_first_definer`]).
    first_definers: Option<Vec<(NodeId, MayDefine)>>,
    /// `Ctx::goes_on`: the run goes on from where its last run stopped.
    pub(crate) goes_on: bool,
    /// Its checks so far ([`Ctx::tick`]).
    ticks: u64,
    /// The reads `unread` took out, each by its index in the reads as
    /// they were then, in order: a point's count of reads made before it
    /// ([`Ctx::reads_made`]) taken before them is moved to the record's
    /// by [`Ctx::reads_kept_of`].
    unread_log: Vec<usize>,
    /// [`Ctx::read_before_placer`]: my reads of a field's reaching
    /// definition are made before the node that placed me.
    before_placer: Option<NodeId>,
    /// [`Ctx::read_before_placer_over`]: the field whose association
    /// list answers my reads first.
    overlay: Option<Field>,
    /// The reads of the pass [`Ctx::begin_again`] started over from that
    /// the second pass's record keeps ([`Ctx::into_product`]).
    passes_before: Vec<ReadRec>,
    /// The ranges of this pass's reads that are of my own cut
    /// ([`Ctx::own_cut_reads`]).
    own_cut: Vec<std::ops::Range<usize>>,
    /// It is no run's ([`Ctx::trial`]).
    trial: bool,
    /// The evaluation a run ahead of its turn is of ([`Ctx::trial_run`]),
    /// and the node's wakes at its last check.
    trial_of: Option<&'a crate::sched::Shared>,
    trial_wakes: u32,
    /// The node's turn had come at the trial's last check.
    trial_turn: bool,
    /// The trial ended because of what moved or the evaluation, not by
    /// what it runs.
    pub(crate) trial_moved: bool,
    trial_ns: u64,
}

/// The check ([`Ctx::tick`]) from which a run's reads are looked at
/// again: a TeX run's 64 checks are a quarter of a million commands,
/// past the longest run of a document's piece or page, so ordinary runs
/// are never looked at, and a run that goes on for ever is looked at a
/// logarithmic number of times and after each re-ask.
const LONG_RUN_TICKS: u64 = 64;

/// A run's placements by operation and arguments.
type PlacedKeys = FxHashMap<(OpId, Arc<[ValueId]>), NodeId>;

fn stop() -> Stop {
    Stop { _private: () }
}

impl<'a> Ctx<'a> {
    pub(crate) fn new(eng: &'a Engine, worker: Option<&'a Worker>, me: &'a Arc<Node>) -> Ctx<'a> {
        // (a client's run beside the node's own leaves its marks alone)
        let merged = !crate::skel::active() && me.woke_merged.swap(false, std::sync::atomic::Ordering::SeqCst);
        Ctx::of(eng, worker, me, merged)
    }

    /// A context that is no run's (`Operation::ahead`): what it reads is
    /// what stands now, waited for by nobody, and what it makes goes
    /// nowhere. The node's own state is left as it is.
    pub(crate) fn trial(eng: &'a Engine, me: &'a Arc<Node>) -> Ctx<'a> {
        let mut cx = Ctx::of(eng, None, me, false);
        cx.trial = true;
        // (on what stands: a start is the node's own run's)
        cx.start = None;
        cx
    }

    /// Whether this is work ahead of its node's turn, not a run in it
    /// (`Operation::ahead`, `sched::Pool::try_held`): what it reads may
    /// not go together yet.
    pub fn is_trial(&self) -> bool {
        self.trial
    }

    /// [`Ctx::trial`] of `me`'s next run (`sched::Pool::try_held`), which
    /// ends early where `sh`'s evaluation stops or collects.
    pub(crate) fn trial_run(eng: &'a Engine, me: &'a Arc<Node>, sh: &'a crate::sched::Shared) -> Ctx<'a> {
        let mut cx = Ctx::trial(eng, me);
        cx.trial_of = Some(sh);
        cx.trial_wakes = me.wakes.load(std::sync::atomic::Ordering::SeqCst);
        cx
    }

    /// The run made ahead of this turn ([`crate::node::Trial`]) for this
    /// one, where it began as this one does (the same text and last run)
    /// and every read of it gives what it gave: committed as a run's that
    /// ended now, its reads checked again there as any run's, against all
    /// that changed since they were made. Its output, if so.
    pub(crate) fn trial_stands(&mut self) -> Option<ValueId> {
        use std::sync::atomic::Ordering::SeqCst;
        let m = {
            let mut t = self.me.trial.lock();
            if !matches!(*t, crate::node::Trial::Made(_)) {
                return None;
            }
            match std::mem::take(&mut *t) {
                crate::node::Trial::Made(m) => m,
                _ => return None,
            }
        };
        let p = m.product;
        let text = p.text.0 == self.product.text.0 && p.text.1 == self.product.text.1;
        // (one that went on from its last run's state chose where by the
        // wake it had: the same is this turn's, `Node::wakes`)
        let from = !p.resumed.get() || (m.wakes == self.me.wakes.load(SeqCst) && !self.me.refuted.load(SeqCst));
        if !text
            || !from
            || !crate::commit::same_record(self.me.record().as_ref(), p.base.as_ref())
            || self.me.moved.load(SeqCst)
            || self.me.parked_on.lock().is_some()
        {
            if crate::sched::run_log() {
                elog!(
                    "try: node {} not taken: text {text}, from {from}, wakes {} then {}, moved {}",
                    self.me.id.raw(),
                    m.wakes,
                    self.me.wakes.load(SeqCst),
                    self.me.moved.load(SeqCst)
                );
            }
            return None;
        }
        let out = p.output;
        let fresh = std::mem::replace(&mut self.product, p);
        if let Some(i) = self.moved_read() {
            if crate::sched::run_log() {
                let rd = &self.product.reads[i];
                let v = self.values();
                let now = read::answer_in(
                    self.eng,
                    self.me,
                    rd.kind(),
                    rd.path(),
                    &mut crate::read::FoldMemo::new(),
                );
                let show = |x: Option<ValueId>| {
                    x.map_or_else(|| "-".to_owned(), |x| v.render(x).chars().take(160).collect::<String>())
                };
                elog!(
                    "try: node {} not taken: read {i} of {}: {} {:?} seen {} now {}",
                    self.me.id.raw(),
                    self.product.reads.len(),
                    rd.kind().field().map(|f| v.render(f.0)).unwrap_or_default(),
                    rd.kind(),
                    show(rd.seen()),
                    show(now)
                );
            }
            self.product = fresh;
            return None;
        }
        self.trial_ns = m.ns;
        Some(out)
    }

    /// How long the run took that this one's product is of
    /// ([`Ctx::trial_stands`]); 0: this one's own.
    pub(crate) fn trial_ns(&self) -> u64 {
        self.trial_ns
    }

    fn of(eng: &'a Engine, worker: Option<&'a Worker>, me: &'a Arc<Node>, woke_merged: bool) -> Ctx<'a> {
        let args = me.args();
        let base = me.record();
        // (a build anew: a node's first run of it knows nothing of the last
        // one's, `Engine::rerun_all`)
        let anew = eng.anew.load(std::sync::atomic::Ordering::Acquire)
            && me.runs.load(std::sync::atomic::Ordering::Relaxed) <= 1;
        let last = base.clone().filter(|r| !r.provisional && !anew);
        Ctx {
            eng,
            worker,
            me,
            args: args.clone(),
            product: Product {
                output: ValueId::UNIT,
                defs: Vec::new(),
                contribs: Vec::new(),
                reads: Vec::new(),
                sources: Vec::new(),
                placements: Vec::new(),
                ranks: Vec::new(),
                claim: 0,
                claim_all: false,
                effect: None,
                place_effects: Vec::new(),
                scope_gen: eng.scope_gen.load(std::sync::atomic::Ordering::Acquire),
                moves_gen: eng.moves_gen.load(std::sync::atomic::Ordering::Acquire),
                struct_gen: eng.struct_gen.load(std::sync::atomic::Ordering::SeqCst),
                unchanged: false,
                own_claim: false,
                at_hole: false,
                state: None,
                resumed: std::cell::Cell::new(false),
                woken_at: None,
                on_park: false,
                settle_now: false,
                waits: Vec::new(),
                looked: crate::FxHashMap::default(),
                frontier: None,
                parked_on: None,
                stood: None,
                base,
                text: (me.op(), args),
                told: false,
            },
            views: Vec::new(),
            ep: u64::MAX,
            follow_at: None,
            seen: FxHashMap::default(),
            unread_log: Vec::new(),
            stop_at: None,
            woke: me.woke.lock().as_ref().map(|w| w.cause.clone()),
            woke_merged,
            placed_keys: None,
            last,
            start: if crate::skel::active() {
                None
            } else {
                crate::start::of(me)
            },
            from_start: false,
            guide: None,
            lost: std::cell::Cell::new(false),
            stuck: None,
            wait_on: None,
            ask: false,
            wait_why: "",
            yielded: false,
            waits_only: false,
            wait_frontier: false,
            ahead_noted: false,
            frontier_pass: false,
            wait_window: false,
            first_definers: None,
            goes_on: false,
            ticks: 0,
            before_placer: None,
            overlay: None,
            passes_before: Vec::new(),
            own_cut: Vec::new(),
            trial: false,
            trial_of: None,
            trial_wakes: 0,
            trial_turn: false,
            trial_moved: false,
            trial_ns: 0,
        }
    }

    /// Starts the run's product again, as at its start (its wake and its
    /// last run kept): a run that goes again from its start in the same
    /// call (a second pass to a candidate the first asked for) commits
    /// what that pass makes, never the first pass's placements, waits or
    /// definitions. The first pass's first `keep` reads, those made
    /// before the read that asked for the second pass, stay as reads only
    /// and are filed with the second's ([`Ctx::into_product`]): where the
    /// second pass ends is the first's choice, made on what it read, past
    /// that candidate too (the fonts and the text that put the page
    /// there). Dropped, nothing the choice rests on re-asked the run: a
    /// run cut at a candidate its page no longer fires at stood until its
    /// text was edited, then was cut elsewhere, and its continuation and
    /// the pages after it ran again (revtex-aps-xe's edit at -j1: 234
    /// runs for 99 nodes, 80 for 75 before). Not the read that asked, nor
    /// any after it, nor any the client said are of the run's own cut
    /// ([`Ctx::own_cut_reads`]: the page so far over its own items, the
    /// pages' objects): those rest on where it is cut, a cycle and not an
    /// input.
    pub fn begin_again(&mut self, keep: usize) {
        let (scope_gen, moves_gen, struct_gen) =
            (self.product.scope_gen, self.product.moves_gen, self.product.struct_gen);
        let fresh = if self.trial {
            Ctx::trial(self.eng, self.me)
        } else {
            Ctx::new(self.eng, self.worker, self.me)
        };
        let mut first = std::mem::replace(&mut self.product, fresh.product);
        first.reads.truncate(keep);
        for r in std::mem::take(&mut self.own_cut).into_iter().rev() {
            if r.start < first.reads.len() {
                first.reads.drain(r.start..r.end.min(first.reads.len()));
            }
        }
        // (not its sources: a scheduling hint of the definers it read,
        // past the read that asked too)
        self.passes_before.extend(first.reads);
        self.product.scope_gen = scope_gen;
        self.product.moves_gen = moves_gen;
        self.product.struct_gen = struct_gen;
        // (and the record the run began on, as `self.last` is kept: the
        // node's record now may be none, a claim's take withdrew it)
        self.product.base = first.base;
        self.views.clear();
        self.follow_at = None;
        self.seen.clear();
        self.unread_log.clear();
        self.stop_at = None;
        self.placed_keys = None;
        self.stuck = None;
        self.wait_on = None;
        self.ask = false;
        self.yielded = false;
        self.waits_only = false;
        self.wait_frontier = false;
        self.goes_on = false;
    }

    /// [`Ctx::read_before_placer`], with the association list field
    /// `overlay` (`[[field, value]…]`, `[field]` for a binding to
    /// nothing), read at my own position, answering first: a field it
    /// has a key for is answered from there, through the same path a
    /// read asks for (the read files that path on `overlay` under its
    /// key, and the key's presence), else before my placer. For a child
    /// whose placer hands it the bindings it holds where the child's text
    /// stands (a picture child: `phitex-tex`'s `pic:` field).
    pub fn read_before_placer_over(&mut self, overlay: Field) {
        self.before_placer = self.me.parent;
        self.overlay = Some(overlay);
    }

    /// The answer to a read of `f` through `p` from the overlay
    /// ([`Ctx::read_before_placer_over`]): `None` where the overlay has no
    /// key for `f` (a read of that presence recorded), else the value
    /// through `p` (`Some(None)`: none), the read recorded on the overlay.
    /// An alias value there is read whole and followed, `p` applied to
    /// what it gives.
    fn overlay_answer(&mut self, f: Field, p: PathId) -> Result<Option<Option<ValueId>>, Stop> {
        let Some(o) = self.overlay else {
            return Ok(None);
        };
        if f == o {
            return Ok(None);
        }
        let bp = self.before_placer.take();
        self.overlay = None;
        let r = self.overlay_answer_(o, f, p);
        self.before_placer = bp;
        self.overlay = Some(o);
        r
    }

    /// Whether my placer's overlay ([`Ctx::read_before_placer_over`]) has a
    /// key for `f`, read where the overlay is, at my own position: before
    /// my placer, which defines it, it is never seen, and a name the placer
    /// had bound was answered by what it was before it (a picture appending
    /// to a list of names one of which its paragraph had made a macro kept
    /// the name).
    fn overlay_holds(&mut self, f: Field) -> Result<bool, Stop> {
        let Some(o) = self.overlay.filter(|&o| o != f) else {
            return Ok(false);
        };
        let has = self.eng.path(&[Step::Has(f.0)]);
        let bp = self.before_placer.take();
        self.overlay = None;
        let r = self.read_path(o, has);
        self.before_placer = bp;
        self.overlay = Some(o);
        Ok(r? == Some(self.values().bool(true)))
    }

    fn overlay_answer_(&mut self, o: Field, f: Field, p: PathId) -> Result<Option<Option<ValueId>>, Stop> {
        let has = self.eng.path(&[Step::Has(f.0)]);
        if self.read_path(o, has)? != Some(self.values().bool(true)) {
            return Ok(None);
        }
        let key = self.eng.path(&[Step::Key(f.0)]);
        let peek = self.peek_path(o, key)?;
        if peek.is_some_and(|x| read::alias_of(self.values(), x).is_some()) {
            let x = self.read_path(o, key)?;
            let y = self.follow_aliases(x)?;
            return Ok(Some(read::apply_path(self.eng, y, p)));
        }
        let mut steps = vec![Step::Key(f.0)];
        if p != PathId::WHOLE {
            steps.extend_from_slice(self.eng.path_steps(p).unwrap_or_default());
        }
        let q = self.eng.path(&steps);
        Ok(Some(self.read_path(o, q)?))
    }

    /// From now on, every read of a field's definition reaching me
    /// (`read`, `read_path`, `read_or_path`, `read_derived`, `def_site`,
    /// `snapshot`, `read_item`) is made, answered and filed as a
    /// read before the node that placed me (`At::Before(placer)`), not
    /// at my position: none of my placer's definitions, nor those of the
    /// children it placed before me, answer it, and a change of them
    /// asks me nothing. For a child whose text stands in the middle of
    /// its placer's (a picture of a figure's run): what the placer had
    /// bound before the child's place it hands over itself, and what it
    /// defines after it the child, as in the text, never sees. My views
    /// (`view_field`, `view`) stay mine: a field the placer defines for
    /// me is read there, and so is my scope depth (`depth`). A node with
    /// no placer reads at its position.
    /// The node my reads of reaching definitions are made before
    /// ([`Ctx::read_before_placer`]): my placer, if I read before it.
    #[must_use]
    pub fn reads_before(&self) -> Option<NodeId> {
        self.before_placer
    }

    pub fn read_before_placer(&mut self) {
        self.before_placer = self.me.parent;
    }

    /// The definition of `f` reaching where my reads are made (`at`,
    /// [`Ctx::here`]): my start's, where it has the field, else the line's.
    fn reach(&mut self, f: Field, at: NodeId) -> Result<Reaching, Stop> {
        if let Some(x) = self.start.as_ref().and_then(|s| s.look(self.eng, f)) {
            // (no change count: the line has yet to say what reaches me)
            self.ep = u64::MAX;
            self.from_start = true;
            return Ok(Reaching {
                value: x,
                by: None,
                provisional: false,
            });
        }
        self.from_start = false;
        reaching_at(self.eng, f, at, false).ok_or_else(stop)
    }

    /// Where a read of a definition reaching me is made
    /// ([`Ctx::read_before_placer`]): the node it is made before, and
    /// the anchor it is filed with.
    fn here(&self) -> (NodeId, Anchor) {
        match self.before_placer {
            Some(p) => (p, Anchor::Before(p)),
            None => (self.me.id, Anchor::Me),
        }
    }

    /// The reads made since my read `from` ([`Ctx::reads_len`]) are of
    /// the products of my own cut (a client's page builder over my own
    /// items): what they answer rests on where the run is cut, so a pass
    /// that ends at a candidate the first asked for keeps none of the
    /// first pass's ([`Ctx::begin_again`]). Kept, a read of the page
    /// params after my own (`tpp:param:vsize` after me, a definition my
    /// own commit makes) re-asked me at that commit, and the page loop
    /// waited on me for good (beamer_second_pass at -j1, no PDF).
    pub fn own_cut_reads(&mut self, from: usize) {
        let to = self.product.reads.len();
        if from < to {
            self.own_cut.push(from..to);
        }
    }

    /// The product, with the output.
    pub(crate) fn into_product(mut self, output: ValueId) -> Product {
        self.product.output = output;
        // (the reads of the passes before a second, `begin_again`, but
        // those the last pass made again with the same answer: one that
        // answered otherwise is kept beside it)
        let reads = std::mem::take(&mut self.passes_before);
        if !reads.is_empty() {
            let mut have: FxHashMap<(ReadKind, PathId, u64), ()> = self
                .product
                .reads
                .iter()
                .map(|r| ((*r.kind(), r.path(), r.seen_raw()), ()))
                .collect();
            let me = self.me.id;
            for r in reads {
                // (not a read of a pass's own product: the output of its
                // `i`-th placement or the `i`-th sibling it claimed name
                // that pass's placements and claims, started again with
                // its product; nor the next contribution after me, which
                // is what follows my own cut)
                let own = match *r.kind() {
                    ReadKind::Placed { .. } | ReadKind::Following { .. } => true,
                    ReadKind::Next { after, .. } => after == Some(me),
                    _ => false,
                };
                if !own && have.insert((*r.kind(), r.path(), r.seen_raw()), ()).is_none() {
                    self.product.reads.push(r);
                }
            }
        }
        self.product.woken_at = match self.woke {
            Some(Cause::Range { by, .. } | Cause::Changed { site: Some(by), .. }) => Some(by),
            _ => None,
        };
        // (woken for a read it kept, of the field it parked on, it was taken for
        // one woken by that answer, its kept reads went unchecked, and one that
        // had moved stood in its record: acm with a section moved, on starts at
        // -j16, 1 build in 6, the PDF right)
        self.product.on_park = !self.woke_merged
            && !self.me.kept_moved.load(std::sync::atomic::Ordering::Acquire)
            && match &self.woke {
                Some(Cause::Range { field, .. } | Cause::Changed { field, .. } | Cause::Rebind { field, .. }) => {
                    *self.me.parked_on.lock() == Some(*field)
                }
                _ => false,
            };
        self.product
    }

    pub fn values(&self) -> &'a Values {
        &self.eng.values
    }

    /// My unit: a read at its end (`At::End`).
    pub fn unit(&self) -> crate::api::UnitId {
        self.me.unit
    }

    pub fn node(&self) -> NodeId {
        self.me.id
    }

    pub fn op(&self) -> OpId {
        self.me.op()
    }

    pub fn args(&self) -> &[ValueId] {
        &self.args
    }

    /// Whether node `n` is on the line, or was: a start may name one its
    /// placer has not placed yet. Then the run ends with nothing made, is
    /// taken off its start and runs once the text before it has
    /// (`sched::keep_for_front`).
    fn there(&self, n: Option<NodeId>) -> bool {
        let ok = n.is_none_or(|n| self.eng.placed_node(n).is_some());
        if !ok {
            self.lost.set(true);
        }
        ok
    }

    /// Whether this evaluation's nodes are given the states they start from
    /// ([`crate::Engine::set_starts`]).
    #[must_use]
    pub fn starts_given(&self) -> bool {
        self.eng.front.on.load(std::sync::atomic::Ordering::Acquire)
            && !self.eng.guide.silent.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Whether I may go on on a guess of my own of what a node has not made
    /// yet: where this evaluation is given starts, until one was wrong
    /// ([`Ctx::guess_missed`]). As a start, wrong once at most: a guess made
    /// again after each miss has no end.
    #[must_use]
    pub fn may_guess(&self) -> bool {
        self.starts_given() && !self.guess_was_wrong()
    }

    /// Whether my start answers a read of `f`.
    fn starts_with(&self, f: Field) -> bool {
        self.start.as_ref().is_some_and(|s| s.has(self.eng, f))
    }

    /// `Err(Stop)` once a commit has refuted a read of this run.
    fn check(&self) -> Result<(), Stop> {
        if crate::skel::active() {
            return if self.guide.is_some_and(crate::guide::GuideCx::stop) {
                Err(stop())
            } else {
                Ok(())
            };
        }
        match self.me.state() {
            State::RunningDirty | State::Inert | State::RunningInert | State::Gone => Err(stop()),
            State::Clean | State::Dirty | State::Running => Ok(()),
        }
    }

    fn record(&mut self, kind: ReadKind, path: PathId, seen: Option<ValueId>) {
        let epoch = if kind.field().is_some() { self.ep } else { u64::MAX };
        self.product.reads.push(ReadRec::new(kind, path, seen, epoch));
    }

    /// The node whose definition a read got (`RunRecord::sources`).
    fn note_source(&mut self, by: Option<NodeId>) {
        if let Some(by) = by
            && self.product.sources.last() != Some(&by)
        {
            self.product.sources.push(by);
        }
    }

    /// How many reads my run has made so far (a mark for
    /// [`Ctx::fields_read_since`]).
    pub fn reads_len(&self) -> usize {
        self.product.reads.len()
    }

    /// The fields my run read from its read `from` on (a mark of
    /// [`Ctx::reads_len`]), with each read's index, in order (a field read
    /// twice is listed twice): a client checking what it read after a
    /// point against what another node may define.
    pub fn fields_read_since(&self, from: usize) -> impl Iterator<Item = (usize, Field)> + '_ {
        self.product
            .reads
            .iter()
            .enumerate()
            .skip(from)
            .filter_map(|(i, r)| r.kind().field().map(|f| (i, f)))
    }

    /// Loads `f`'s change count before a read of it ([`ReadRec::epoch`]).
    fn before_read(&mut self, f: Field) {
        self.ep = self.eng.field_epoch(f);
    }

    /// A family snapshot (docs/spec-state-model.md §2.1, §9): the value
    /// folding the reaching definitions of every field whose name starts
    /// with `family`'s name (`cat:`, `param:`, `count:` …) at my position,
    /// as a list of `[field, value]` pairs in field order; unrecorded (no
    /// read is filed), cached by content in the store. A client loads a
    /// whole table from it and records only the items it uses
    /// (`read_item`). The body is the rewrite's; the test is
    /// tests/snapshot.rs.
    pub fn snapshot(&mut self, family: Field) -> Result<ValueId, Stop> {
        self.check()?;
        let v = self.values();
        let Some(prefix) = v.as_str(family.0) else {
            return Ok(v.list(Vec::new()));
        };
        let has = |f: Field| v.with_str(f.0, |s| s.starts_with(prefix.as_str())).unwrap_or(false);
        // (the family's fields: those with a definition filed in some
        // segment, and those the environment holds now; one reaching me
        // is defined in a segment before me or is the environment's)
        let mut fields: Vec<Field> = Vec::new();
        for sid in self.eng.order.all() {
            let seg = self.eng.seg(sid);
            let inner = seg.inner.read();
            fields.extend(inner.defs.keys().copied().filter(|&f| has(f)));
        }
        fields.extend(self.eng.env.values.read().keys().copied().filter(|&f| has(f)));
        fields.sort_unstable_by_key(|f| f.0.raw());
        fields.dedup();
        let mut pairs = Vec::with_capacity(fields.len());
        let (at, _) = self.here();
        for f in fields {
            let r = reaching_at(self.eng, f, at, false).ok_or_else(stop)?;
            self.note_source(r.by);
            if let Some(x) = r.value {
                pairs.push(v.list(vec![f.0, x]));
            }
        }
        // (interned by content: the same definitions reaching give the
        // same value wherever they reach)
        Ok(v.list(pairs))
    }

    /// Records a read of `f` answered `seen`, as `read` would have
    /// recorded it, without answering it again: a client that loaded
    /// `f`'s value from a snapshot and used it files the read here, so a
    /// definition of `f` reaching me that differs from `seen` re-asks me
    /// (docs/spec-state-model.md §2.1).
    pub fn read_item(&mut self, f: Field, seen: Option<ValueId>) -> Result<(), Stop> {
        self.check()?;
        if self.seen.contains_key(&f) {
            return Ok(());
        }
        // (no change count: the value was loaded before now, so the
        // commit checks the read whatever its field's count says)
        self.ep = u64::MAX;
        let (_, anchor) = self.here();
        self.record(ReadKind::Field { f, at: anchor }, PathId::WHOLE, seen);
        self.seen.insert(f, seen);
        Ok(())
    }

    /// The definition of `f` reaching me, or the environment's value; an
    /// alias definition followed ([`Ctx::define_alias`]).
    pub fn read(&mut self, f: Field) -> Result<Option<ValueId>, Stop> {
        self.check()?;
        if let Some(&x) = self.seen.get(&f) {
            return Ok(x);
        }
        if let Some(x) = self.overlay_answer(f, PathId::WHOLE)? {
            self.seen.insert(f, x);
            return Ok(x);
        }
        self.before_read(f);
        let (at, anchor) = self.here();
        let r = self.reach(f, at)?;
        self.note_source(r.by);
        self.wait_for_settling(&r)?;
        self.wait_for_routine(f, &r, at)?;
        self.hold_at_frontier(f, at)?;
        self.record(ReadKind::Field { f, at: anchor }, PathId::WHOLE, r.value);
        let x = self.follow_aliases(r.value)?;
        self.seen.insert(f, x);
        Ok(x)
    }

    /// A read of a field the settling layer defines (`Engine::settle_marked`)
    /// by a node outside it, with a page's routine between the definition
    /// reaching me and me that has not committed: the run waits for that
    /// routine, which may define the field before me, as at one thread,
    /// where it runs first. Read now, the answer was the one before the
    /// routine, and the routine's commit asked the run again and every
    /// routine after it (floats2col at -j16 in debug builds, 221 finisher
    /// runs for 194, a race each: text between a routine and the frontier
    /// the page loop had passed). No cycle: the wait is on a node before
    /// me, parked, its worker freed (`Ctx::wait_for_settling`).
    fn wait_for_routine(&mut self, f: Field, r: &crate::read::Reaching, at: NodeId) -> Result<(), Stop> {
        // (a run on a client's own state waits for nothing, `crate::skel`)
        if crate::skel::active() {
            return Ok(());
        }
        let eng = self.eng;
        if self.trial {
            return Ok(());
        }
        if self.from_start
            || at != self.me.id
            || !self.has_other_threads()
            || !eng.settle_marked(f)
            || eng.op(self.me.op()).settles_at_quiet()
        {
            return Ok(());
        }
        let lo =
            r.by.and_then(|b| eng.placed_node(b))
                .map_or_else(|| read::unit_start(eng, self.me), |b| b.pos_hint());
        if let Some(x) = read::on_one_layout(eng, || read::settling_hole_between(eng, self.me, lo)) {
            self.wait_on = Some(x);
            self.wait_why = "wait_for_routine";
            return Err(stop());
        }
        Ok(())
    }

    /// A definition reaching me that is a settling node's prediction
    /// (`Operation::settles_at_quiet`, filed before its first run), where
    /// I am no settling node: the run stops, and runs again once that
    /// node commits (or at the next quiet point), instead of going on on
    /// a guess the last ones missed. That node's reader as the page
    /// loop is its finisher's: TeX's own chain from a routine to the text
    /// after it.
    fn wait_for_settling(&mut self, r: &crate::read::Reaching) -> Result<(), Stop> {
        // (a run on a client's own state waits for nothing, `crate::skel`)
        if self.trial || crate::skel::active() {
            return Ok(());
        }
        // (a definition a stale run committed, its node to run again
        // (`Node::unwalked`): the run waits for that node's next commit,
        // instead of going on on a value that commit takes back and
        // running again. A page's routine ran on a float list a piece
        // re-asked mid-run had filed, every routine after it again with
        // it: floats2col at -j16, 765 and 3 151 finisher runs for 194,
        // accl 27139, 27141). No wait cycle: only for a node before me
        // in the document's order, so each such wait is on an earlier
        // node than the waiter and none comes back round; a wait parks
        // the run (`sched::park_waiting`) and frees its worker, and the
        // node waited for is dirty and queued (re-asked while it ran),
        // so it runs at -j1 too; and a quiet point walks every node's
        // fields left unwalked before it lets the waits go, so no such
        // wait outlives it (`sched::run_worker`'s assertion)
        if let Some(by) = r.by
            && by != self.me.id
            && let Some(x) = self.eng.placed_node(by)
            && x.transient.load(std::sync::atomic::Ordering::Acquire)
            && x.pos_hint() < self.me.pos_hint()
        {
            self.wait_on = Some(by);
            self.wait_why = "wait_for_settling";
            return Err(stop());
        }
        if !r.provisional {
            return Ok(());
        }
        let Some(by) = r.by else { return Ok(()) };
        let settles = |n: NodeId| {
            self.eng
                .placed_node(n)
                .is_some_and(|x| self.eng.op(x.op()).settles_at_quiet())
        };
        if by == self.me.id || !settles(by) || self.eng.op(self.me.op()).settles_at_quiet() {
            return Ok(());
        }
        // (a prediction left by a node clean on a run of its own: no
        // commit of it is coming to wait for)
        if crate::sched::settled_node(self.eng, by) {
            return Ok(());
        }
        self.wait_on = Some(by);
        self.wait_why = "wait_for_settling";
        Err(stop())
    }

    /// A read of a field the settling layer defines
    /// (`Operation::settles_at_quiet`; `Engine::settle_marks`) by a node
    /// outside it that stands past the layer's frontier
    /// (`Ctx::set_frontier`): the run
    /// stops, and runs again once the frontier passes it. Past the
    /// frontier the layer may yet place a node before the reader, whose
    /// definition the read would meet (TeX's text after a page's break
    /// reads what that page's routine defined): read now, the answer is
    /// one the reader's run is thrown away for once that node comes.
    fn hold_at_frontier(&mut self, f: Field, at: NodeId) -> Result<(), Stop> {
        // (a run on a client's own state waits for nothing, `crate::skel`)
        if crate::skel::active() {
            return Ok(());
        }
        use std::sync::atomic::Ordering::{Acquire, Relaxed};
        let eng = self.eng;
        if self.trial {
            return Ok(());
        }
        let fr = eng.frontier.load(Acquire);
        // (the speculation window, docs/spec-window.md: this run's distance
        // past the frontier noted at its first read, for a refutation of
        // it to narrow the window; past the window, held there)
        // (a run the window let go is not held by it again: its pass,
        // taken here; one thread runs everything in order, nothing to
        // hold)
        if !self.ahead_noted {
            self.ahead_noted = true;
            // (one on a guide's start is as good as at the front)
            let d = crate::sched::window_distance(eng, self.me, fr)
                .filter(|_| self.start.is_none() || eng.guide.trail.read().is_none());
            self.me.ahead.store(d.map_or(0, |d| d + 1), Relaxed);
            let pass = self.me.window_pass.swap(false, Relaxed);
            if !pass && self.has_other_threads() && d.is_some_and(|d| crate::sched::beyond_window(eng, d)) {
                eng.window_stats[0].fetch_add(1, Relaxed);
                self.me.held_window.store(true, Relaxed);
                self.wait_frontier = true;
                self.wait_window = true;
                return Err(stop());
            }
            self.me.held_window.store(false, Relaxed);
        }
        if fr == 0
            || self.from_start
            || self.frontier_pass
            || !eng.settle_marked(f)
            || eng.op(self.me.op()).settles_at_quiet()
        {
            return Ok(());
        }
        // (a read made before my placer, `Ctx::read_before_placer`, or
        // before a node named, stands where that node does: the layer
        // places nothing behind the frontier)
        let past = if at == self.me.id {
            crate::sched::past_frontier(eng, self.me, fr)
        } else {
            eng.placed_node(at)
                .is_none_or(|x| crate::sched::past_frontier(eng, x, fr))
        };
        if !past {
            return Ok(());
        }
        eng.frontier_held.fetch_add(1, Relaxed);
        self.me.held_window.store(false, Relaxed);
        if crate::sched::run_log() {
            elog!(
                "frontier: read held node {} field {} at {}",
                self.me.id.raw(),
                self.values().render(f.0),
                fr.saturating_sub(1)
            );
        }
        self.wait_frontier = true;
        Err(stop())
    }

    /// The settling layer's frontier, from this run's commit: the node
    /// past which it may yet place nodes (`None`: it places none, every
    /// reader is free). A reader of a field the layer defines past it
    /// waits for it to pass ([`Ctx::read`]).
    /// The speculation window is on and has never narrowed in this
    /// evaluation (docs/spec-window.md): the page layer has refuted no run
    /// of the text ahead of it, its routines and the text exchange nothing
    /// a run ahead missed. Once one is refuted it stays so, whatever W
    /// grows back to: the exchange is the document's.
    pub fn spec_window_whole(&self) -> bool {
        use std::sync::atomic::Ordering::Acquire;
        self.eng.window_on.load(Acquire)
            && self.eng.window_stats[1].load(Acquire) == 0
            && self.eng.window.load(Acquire) >= crate::sched::WINDOW_MAX
    }

    pub fn set_frontier(&mut self, at: Option<NodeId>) {
        self.product.frontier = Some(at);
    }

    /// `x` with each alias definition it is followed: a read of the
    /// aliased field before the alias's node, recorded as mine
    /// ([`Ctx::define_alias`]).
    fn follow_aliases(&mut self, mut x: Option<ValueId>) -> Result<Option<ValueId>, Stop> {
        for _ in 0..32 {
            let Some((g, at, c)) = x.and_then(|y| read::alias_parts(self.values(), y)) else {
                return Ok(x);
            };
            let y = match self.read_at_raw(g, At::Before(at))? {
                FieldAt::Def(y, _) => Some(y),
                FieldAt::Unset | FieldAt::Gone => None,
            };
            // (an alias plus an offset, a relation on an alias: the
            // target's integer plus it; an alias of one, the offset carried)
            let v = self.values();
            x = match y.and_then(|z| read::alias_parts(v, z)) {
                Some((h, hat, k)) => Some(read::alias_value_plus(v, h, hat, k.wrapping_add(c))),
                None => read::alias_target_plus(v, y, c),
            };
        }
        Ok(x)
    }

    /// `f` := the value of `g` reaching node `at` (`At::Before(at)`), an
    /// alias: a reader of `f` that this definition reaches is answered
    /// with that value and reads `g` there itself, so a change of `g`'s
    /// definition reaching `at` asks that reader again and never me; an
    /// alias of an alias is followed. For a value a run passes on without
    /// looking at it (a page-layer register's symbol copied into another
    /// register, docs/spec-state-model.md §2.2).
    pub fn define_alias(&mut self, f: Field, g: Field, at: NodeId, loc: Locality) {
        let x = read::alias_value(self.values(), g, at);
        self.product.defs.push(DefRec {
            f,
            loc,
            value: x,
            rel: None,
        });
    }

    /// The definition of `f` reaching another position; an alias
    /// definition followed ([`Ctx::define_alias`]).
    pub fn read_at(&mut self, f: Field, at: At) -> Result<FieldAt, Stop> {
        let r = self.read_at_raw(f, at)?;
        if let FieldAt::Def(x, by) = r
            && read::alias_of(self.values(), x).is_some()
        {
            return Ok(match self.follow_aliases(Some(x))? {
                Some(y) => FieldAt::Def(y, by),
                None => FieldAt::Unset,
            });
        }
        Ok(r)
    }

    /// [`Ctx::read_at`] with an alias definition as it is.
    fn read_at_raw(&mut self, f: Field, at: At) -> Result<FieldAt, Stop> {
        self.check()?;
        if let At::Before(n) | At::AfterOwn(n) = at
            && !self.there(Some(n))
        {
            return Err(stop());
        }
        // (what my start says reaches there, and from which node: both asked
        // of the line once, as what it says reaches me)
        if let Some(s) = self.start.as_ref()
            && let Some((anchor, (value, by))) = match at {
                At::Before(n) => s.look_at(f, n, false).map(|x| (Anchor::Before(n), x)),
                At::AfterOwn(n) => s.look_at(f, n, true).map(|x| (Anchor::AfterOwn(n), x)),
                At::Final | At::End(_) => None,
            }
        {
            let r = Reaching {
                value,
                by,
                provisional: false,
            };
            for p in [SITE, PathId::WHOLE] {
                self.ep = u64::MAX;
                self.record(ReadKind::Field { f, at: anchor }, p, through(self.eng, r, p));
            }
            return Ok(value.map_or(FieldAt::Unset, |x| FieldAt::Def(x, by)));
        }
        self.before_read(f);
        let (anchor, r) = match at {
            At::Before(n) => (Anchor::Before(n), reaching_at(self.eng, f, n, false)),
            At::AfterOwn(n) => (Anchor::AfterOwn(n), reaching_at(self.eng, f, n, true)),
            At::Final => (Anchor::Final, Some(crate::read::final_read(self.eng, f))),
            At::End(u) => (
                Anchor::End(u),
                Some(read::on_one_layout(self.eng, || {
                    read::reaching_visible(self.eng, f, Pos(self.eng.unit(u).end.0 - 1), true)
                })),
            ),
        };
        if let (Some(x), Anchor::Before(n) | Anchor::AfterOwn(n)) = (&r, &anchor) {
            let n = if matches!(anchor, Anchor::Before(_)) {
                *n
            } else {
                self.me.id
            };
            self.note_source(x.by);
            self.wait_for_settling(x)?;
            self.hold_at_frontier(f, n)?;
        }
        self.record(
            ReadKind::Field { f, at: anchor },
            PathId::WHOLE,
            r.and_then(|x| x.value),
        );
        Ok(match r {
            None => FieldAt::Gone,
            Some(x) => match x.value {
                Some(v) => FieldAt::Def(v, x.by),
                None => FieldAt::Unset,
            },
        })
    }

    /// My read of `f` at `at` (made by [`Ctx::read_at`]) taken as having
    /// answered `seen`: the run went on as though `seen` were there, a
    /// guess of what a node yet to commit defines. A definition reaching
    /// there that is `seen` asks nothing of me; any other re-asks me, as
    /// for a read. (The page loop's fold on a trusted give-back guess,
    /// docs/spec-window.md: read as unset, the finisher's give-back
    /// equal to the guess ran each page step again.)
    pub fn read_at_as(&mut self, f: Field, at: At, seen: Option<ValueId>) {
        let anchor = match at {
            At::Before(n) => Anchor::Before(n),
            At::AfterOwn(n) => Anchor::AfterOwn(n),
            At::Final => Anchor::Final,
            At::End(u) => Anchor::End(u),
        };
        if let At::Before(n) | At::AfterOwn(n) = at {
            self.there(Some(n));
        }
        // (the change count the read loaded, kept: a definition made
        // since it has the commit check it, and one that has not leaves
        // it to the definer's re-ask, which compares with `seen`. Checked
        // whatever the count, a read of a give-back not made yet was found
        // other than the guess at the reader's own commit, and ran it
        // again: census_plain, 92 of 110 page steps run again)
        let ep = self
            .product
            .reads
            .iter()
            .rev()
            .find(|r| matches!(r.kind(), ReadKind::Field { f: g, at } if *g == f && *at == anchor))
            .map_or(u64::MAX, |r| r.epoch);
        self.unread(f);
        self.ep = ep;
        self.record(ReadKind::Field { f, at: anchor }, PathId::WHOLE, seen);
        self.seen.insert(f, seen);
    }

    /// [`Ctx::read_at`] at the line's end (`At::Final`, a loop-back
    /// read) through a path: the run depends only on the path's answer
    /// (an alias definition: on all of it, followed). None: no value
    /// there, or the path does not apply.
    pub fn read_final_path(&mut self, f: Field, p: PathId) -> Result<Option<ValueId>, Stop> {
        self.check()?;
        self.before_read(f);
        let r = crate::read::final_read(self.eng, f);
        if let Some(x) = r.value
            && read::alias_of(self.values(), x).is_some()
        {
            self.record(ReadKind::Field { f, at: Anchor::Final }, PathId::WHOLE, r.value);
            let y = self.follow_aliases(r.value)?;
            return Ok(read::apply_path(self.eng, y, p));
        }
        let x = through(self.eng, r, p);
        self.record(ReadKind::Field { f, at: Anchor::Final }, p, x);
        Ok(x)
    }

    /// The answer `read_path` would give, with no read recorded: the run
    /// depends on nothing of it. For a reader that looks first and then
    /// records a narrower read covering what it used of the answer (each
    /// element it checked: `Step::Within` of them), and goes by that
    /// read's answer, never by this one alone.
    pub fn peek_path(&mut self, f: Field, p: PathId) -> Result<Option<ValueId>, Stop> {
        self.check()?;
        if let Some(q) = self.overlay_path(f, p) {
            let o = self.overlay.unwrap_or(f);
            return Ok(self.peek_at(o, q, self.me.id).flatten());
        }
        let (at, _) = self.here();
        reaching_at(self.eng, f, at, false).ok_or_else(stop)?;
        Ok(self.peek_at(f, p, at).flatten())
    }

    /// The value of `f` reaching me, with no read recorded (none where it
    /// is an alias definition, which only a read follows): for a client
    /// that looks first and records what it used with
    /// [`Ctx::note_path`] (`PathId::WHOLE`).
    pub fn peek_field(&mut self, f: Field) -> Result<Option<Option<ValueId>>, Stop> {
        self.check()?;
        if let Some(q) = self.overlay_path(f, PathId::WHOLE) {
            let o = self.overlay.unwrap_or(f);
            return Ok(self.peek_at(o, q, self.me.id));
        }
        let (at, _) = self.here();
        reaching_at(self.eng, f, at, false).ok_or_else(stop)?;
        Ok(self.peek_at(f, PathId::WHOLE, at))
    }

    /// `f` through `p` reaching node `at`, unrecorded: `None` where the
    /// definition is an alias (only a read follows one) or none reaches
    /// (a gone node); else the answer.
    fn peek_at(&self, f: Field, p: PathId, at: NodeId) -> Option<Option<ValueId>> {
        let r = match self
            .start
            .as_ref()
            .and_then(|s| s.look(self.eng, f))
            .filter(|_| at == self.here().0)
        {
            Some(value) => Reaching {
                value,
                by: None,
                provisional: false,
            },
            None => reaching_at(self.eng, f, at, false)?,
        };
        if r.value.is_some_and(|x| read::alias_of(self.values(), x).is_some()) {
            return None;
        }
        Some(read::through_at(self.eng, self.me.id, r, p, at, false))
    }

    /// Where the overlay ([`Ctx::read_before_placer_over`]) has a key for
    /// `f` (looked at, unrecorded): the path on the overlay that answers
    /// `f` through `p`.
    fn overlay_path(&self, f: Field, p: PathId) -> Option<PathId> {
        let o = self.overlay.filter(|&o| o != f)?;
        let has = self.eng.path(&[Step::Has(f.0)]);
        if self.peek_at(o, has, self.me.id).flatten() != Some(self.values().bool(true)) {
            return None;
        }
        let mut steps = vec![Step::Key(f.0)];
        if p != PathId::WHOLE {
            steps.extend_from_slice(self.eng.path_steps(p).unwrap_or_default());
        }
        Some(self.eng.path(&steps))
    }

    /// Records a read of `f` through path `p` answered `seen`, as
    /// `read_path` records one, without answering it: a client that
    /// looked first ([`Ctx::peek_path`]) and used `seen` of the answer
    /// files what it used here. A definition of `f` whose answer through
    /// `p` differs from `seen` re-asks me, one already made before this
    /// record as well (the commit checks the read whatever the field's
    /// change count says). With an overlay, filed where the look was
    /// answered, with the key's presence.
    pub fn note_path(&mut self, f: Field, p: PathId, seen: Option<ValueId>) -> Result<(), Stop> {
        self.check()?;
        self.ep = u64::MAX;
        if let Some(o) = self.overlay.filter(|&o| o != f) {
            let q = self.overlay_path(f, p);
            let has = self.eng.path(&[Step::Has(f.0)]);
            let b = self.values().bool(q.is_some());
            self.record(ReadKind::Field { f: o, at: Anchor::Me }, has, Some(b));
            if let Some(q) = q {
                self.ep = u64::MAX;
                self.record(ReadKind::Field { f: o, at: Anchor::Me }, q, seen);
                return Ok(());
            }
            self.ep = u64::MAX;
        }
        let (_, anchor) = self.here();
        self.record(ReadKind::Field { f, at: anchor }, p, seen);
        Ok(())
    }

    /// A read of a kept run ([`crate::TraceRead::Field`]) made again: `f`
    /// through `p` as it reaches me, recorded as [`Ctx::read_path`]
    /// records it (it waits where [`Ctx::read`] waits). What reaches me
    /// whole, whether it is the environment's, and the answer through
    /// `p`; an alias definition is answered as itself, unfollowed.
    pub fn read_again(&mut self, f: Field, p: PathId) -> Result<(Option<ValueId>, bool, Option<ValueId>), Stop> {
        self.check()?;
        self.before_read(f);
        let (at, anchor) = self.here();
        let r = reaching_at(self.eng, f, at, false).ok_or_else(stop)?;
        self.note_source(r.by);
        self.wait_for_settling(&r)?;
        self.wait_for_routine(f, &r, at)?;
        self.hold_at_frontier(f, at)?;
        let (whole, env) = (r.value, r.by.is_none());
        let x = through(self.eng, r, p);
        self.record(ReadKind::Field { f, at: anchor }, p, x);
        Ok((whole, env, x))
    }

    /// `read` through a path: the run depends only on the path's answer
    /// (an alias definition: on all of it, followed).
    pub fn read_path(&mut self, f: Field, p: PathId) -> Result<Option<ValueId>, Stop> {
        self.check()?;
        if let Some(x) = self.overlay_answer(f, p)? {
            return Ok(x);
        }
        self.before_read(f);
        let (at, anchor) = self.here();
        let r = self.reach(f, at)?;
        self.note_source(r.by);
        if let Some(x) = r.value
            && read::alias_of(self.values(), x).is_some()
        {
            self.record(ReadKind::Field { f, at: anchor }, PathId::WHOLE, r.value);
            let y = self.follow_aliases(r.value)?;
            return Ok(read::apply_path(self.eng, y, p));
        }
        let x = through(self.eng, r, p);
        self.record(ReadKind::Field { f, at: anchor }, p, x);
        Ok(x)
    }

    /// Whether each field named by element `index` of what `proj` gives of
    /// field `list` reaching me, but those of `known`, holds a value whose
    /// `class` projection is 0 or more: a names read ([`Step::Names`]), which
    /// a list grown by names that pass leaves standing. `own`: the fields
    /// I have bound to values that do not pass, where I ask (what reaches
    /// me is not what I would see of them); a list that names one, now or
    /// once it has grown, does not pass. A list my placer's
    /// overlay holds, or an alias: none, nothing recorded but that.
    pub fn read_names(
        &mut self,
        list: Field,
        proj: crate::ProjId,
        index: u32,
        known: &[Field],
        own: &[Field],
        class: crate::ProjId,
    ) -> Result<Option<bool>, Stop> {
        self.check()?;
        let v = self.values();
        if self.overlay_holds(list)? {
            return Ok(None);
        }
        let known = v.list(known.iter().map(|f| f.0).collect());
        let own = v.list(own.iter().map(|f| f.0).collect());
        let spec = v.list(vec![
            list.0,
            v.int(i64::from(proj.0)),
            v.int(i64::from(index)),
            known,
            own,
            v.int(i64::from(class.0)),
            self.overlay.map_or(ValueId::UNIT, |o| o.0),
        ]);
        let p = self.eng.path(&[Step::Names(spec)]);
        self.before_read(list);
        let (at, anchor) = self.here();
        let r = self.reach(list, at)?;
        self.note_source(r.by);
        if r.value.is_some_and(|x| read::alias_of(v, x).is_some()) {
            return Ok(None);
        }
        let x = read::through_at(self.eng, self.me.id, r, p, at, false);
        // (its fields are found where it is asked: its answer is checked at
        // the commit whatever `list`'s change count says,
        // `RunRecord::read_holds`)
        self.record(ReadKind::Field { f: list, at: anchor }, p, x);
        if let Some(o) = self.overlay {
            self.before_read(o);
            self.record(ReadKind::Field { f: o, at: Anchor::Me }, p, x);
        }
        Ok(Some(x == Some(v.bool(true))))
    }

    /// A derived read (`Step::Derived`): the field named `prefix`, the
    /// digits of `v + j`, `suffix`, where `v` is the integer value of
    /// `base` (0 where none) reaching me, read where it reaches me and
    /// answered through `then`. The run depends on that answer alone:
    /// recorded as a read of `base` and one of the named field, each
    /// through the same path, whose answer either re-asks by computing the
    /// name again (so a move of `v` that names a field holding what the
    /// old one held leaves me standing). The answer, and the field named
    /// now. (An alias definition on either field: a whole read of each,
    /// followed, as `read_path` reads one.)
    pub fn read_derived(
        &mut self,
        base: Field,
        prefix: &str,
        j: i64,
        suffix: &str,
        then: PathId,
    ) -> Result<(Option<ValueId>, Field), Stop> {
        self.check()?;
        let v = self.values();
        let spec = v.list(vec![base.0, v.str(prefix), v.int(j), v.str(suffix)]);
        // (an overlay, `Ctx::read_before_placer_over`: the base and the
        // named field read as reads are, the name made from the first)
        if self.overlay.is_some() {
            let b = self.read(base)?;
            let g = read::derived_name(v, spec, b).ok_or_else(stop)?;
            let x = self.read(g)?;
            return Ok((read::apply_path(self.eng, x, then), g));
        }
        let mut steps = vec![Step::Derived(spec)];
        if then != PathId::WHOLE {
            steps.extend_from_slice(self.eng.path_steps(then).unwrap_or_default());
        }
        let p = self.eng.path(&steps);
        self.before_read(base);
        let (at, anchor) = self.here();
        let rb = self.reach(base, at)?;
        let ep_base = self.ep;
        self.note_source(rb.by);
        self.wait_for_settling(&rb)?;
        self.hold_at_frontier(base, at)?;
        let g = read::derived_name(v, spec, rb.value).ok_or_else(stop)?;
        self.before_read(g);
        let rg = self.reach(g, at)?;
        let ep_g = self.ep;
        self.note_source(rg.by);
        self.wait_for_settling(&rg)?;
        self.hold_at_frontier(g, at)?;
        let aliased = |x: Option<ValueId>| x.is_some_and(|x| read::alias_of(v, x).is_some());
        if aliased(rb.value) || aliased(rg.value) {
            let b = self.read(base)?;
            let g2 = read::derived_name(v, spec, b).ok_or_else(stop)?;
            let x = self.read(g2)?;
            return Ok((read::apply_path(self.eng, x, then), g2));
        }
        // (the start's: the name and its value are known here, the line's
        // are asked when the read is checked)
        let x = if self.start.is_some() {
            read::apply_path(self.eng, rg.value, then)
        } else {
            read::through_at(self.eng, self.me.id, rg, p, at, false)
        };
        self.ep = ep_base;
        self.record(ReadKind::Field { f: base, at: anchor }, p, x);
        self.ep = ep_g;
        self.record(ReadKind::Field { f: g, at: anchor }, p, x);
        Ok((x, g))
    }

    /// `read` with one look-up, answered whole or through `p` as
    /// `through_path` decides from the value itself: where it is true the
    /// run depends only on `p`'s answer (recorded as `read_path` records
    /// it, and not kept as the field's whole value, so a later `read` of
    /// `f` records that too); where false, a whole read as `read` makes.
    /// The value reaching me, and whether `p` was taken. (An alias
    /// definition is read whole, followed.)
    pub fn read_or_path(
        &mut self,
        f: Field,
        p: PathId,
        through_path: impl FnOnce(&Values, ValueId) -> bool,
    ) -> Result<(Option<ValueId>, bool), Stop> {
        self.check()?;
        if let Some(&x) = self.seen.get(&f) {
            return Ok((x, false));
        }
        if let Some(x) = self.overlay_answer(f, PathId::WHOLE)? {
            self.seen.insert(f, x);
            return Ok((x, false));
        }
        self.before_read(f);
        let (at, anchor) = self.here();
        let r = self.reach(f, at)?;
        self.note_source(r.by);
        self.wait_for_settling(&r)?;
        self.hold_at_frontier(f, at)?;
        if let Some(x) = r.value
            && read::alias_of(self.values(), x).is_none()
            && through_path(self.values(), x)
        {
            let y = read::apply_path(self.eng, Some(x), p);
            self.record(ReadKind::Field { f, at: anchor }, p, y);
            return Ok((Some(x), true));
        }
        self.record(ReadKind::Field { f, at: anchor }, PathId::WHOLE, r.value);
        let x = self.follow_aliases(r.value)?;
        self.seen.insert(f, x);
        Ok((x, false))
    }

    /// The node whose definition of `f` reaches me (None: the environment).
    pub fn def_site(&mut self, f: Field) -> Result<Option<NodeId>, Stop> {
        self.check()?;
        self.before_read(f);
        let (at, anchor) = self.here();
        let r = reaching_at(self.eng, f, at, false).ok_or_else(stop)?;
        self.note_source(r.by);
        let seen = through(self.eng, r, SITE);
        self.record(ReadKind::Field { f, at: anchor }, SITE, seen);
        Ok(r.by)
    }

    /// The environment's value of `f`, whatever is defined before me.
    pub fn env(&mut self, f: Field) -> Result<Option<ValueId>, Stop> {
        self.check()?;
        self.before_read(f);
        let x = read::env_value(self.eng, f);
        self.record(ReadKind::Env { f }, PathId::WHOLE, x);
        Ok(x)
    }

    /// [`Ctx::env`] through a path: the run depends only on the path's
    /// answer (an element of a list the client gives; a change of another
    /// element asks it nothing).
    pub fn env_path(&mut self, f: Field, p: PathId) -> Result<Option<ValueId>, Stop> {
        self.check()?;
        self.before_read(f);
        let x = read::apply_path(self.eng, read::env_value(self.eng, f), p);
        self.record(ReadKind::Env { f }, p, x);
        Ok(x)
    }

    pub fn define(&mut self, f: Field, x: ValueId) {
        self.define_with(f, x, Locality::Local);
    }

    /// A definition at the locality's depth (`Locality`): the commit
    /// files it with its depth, from my brackets (`set_effect`, or my
    /// operation's `effect`) and the depth reaching me.
    pub fn define_with(&mut self, f: Field, x: ValueId, loc: Locality) {
        self.product.defs.push(DefRec {
            f,
            loc,
            value: x,
            rel: None,
        });
    }

    /// `f` := the integer definition of `f` reaching me, plus `c`. Kept as
    /// a relation: when its input changes the engine recomputes it without
    /// running me, and once this operation has made one, its pending nodes
    /// are given it ahead of their runs. This is how a counter chain is not
    /// a chain of runs. The run need not read `f` first.
    pub fn define_rel(&mut self, f: Field, c: i64) {
        self.define_rel_with(f, c, Locality::Local);
    }

    /// [`Ctx::define_rel`] at a locality: `Global`, the value reaching me
    /// (the innermost binding seen here) plus `c`, standing past the
    /// scopes I am in (a global `\advance` inside an environment).
    pub fn define_rel_with(&mut self, f: Field, c: i64, loc: Locality) {
        self.product.defs.push(DefRec {
            f,
            loc,
            value: ValueId::UNIT,
            rel: Some(Rel::Add(c)),
        });
    }

    /// `f` := the definition of `f` reaching me with the items of list
    /// `items` appended by the client's append ([`Engine::set_append`]),
    /// at a locality: a relation as [`Ctx::define_rel`]'s, recomputed in
    /// place when the value reaching me moves (a list each node adds to,
    /// microtype's `\\MT@font@list`, is not a chain of runs). The run need
    /// not read `f`.
    pub fn define_append_with(&mut self, f: Field, items: ValueId, loc: Locality) {
        self.product.defs.push(DefRec {
            f,
            loc,
            value: ValueId::UNIT,
            rel: Some(Rel::Append(items)),
        });
    }

    /// Adds `x` to `f`'s contributions at my position.
    pub fn contribute(&mut self, f: Field, x: ValueId) {
        self.product.contribs.push((f, x));
    }

    /// A bound's label: None when the node named is gone (the read
    /// answers none, as a read at a gone node does, `FieldAt::Gone`).
    fn bound(&self, n: Option<NodeId>) -> Option<Pos> {
        match n {
            Some(n) => pos_of(self.eng, n),
            None => Some(read::unit_start(self.eng, self.me)),
        }
    }

    /// The fold's value; None where a bound is gone.
    fn fold_value(
        &mut self,
        f: Field,
        from: Option<NodeId>,
        to: Option<NodeId>,
        incl: bool,
    ) -> Result<Option<ValueId>, Stop> {
        self.check()?;
        if !(self.there(from) && self.there(to)) {
            return Err(stop());
        }
        self.before_read(f);
        // (the bounds' labels and the fold between them on one layout)
        read::on_one_layout(self.eng, || {
            let Some(fp) = self.bound(from) else {
                return Ok(None);
            };
            let tp = match to {
                Some(n) => pos_of(self.eng, n),
                None => Some(pos_of(self.eng, self.me.id).ok_or_else(stop)?),
            };
            if let Some(tp) = tp {
                read::trace_inverted(self.eng, "run", self.me, f, (from, fp), (to, read::end_of(tp, incl)));
            }
            Ok(tp.map(|tp| read::fold(self.eng, f, Some(fp), Some(read::end_of(tp, incl)))))
        })
    }

    /// The monoid's empty value: a fold whose bound is gone.
    fn empty(&self, f: Field) -> ValueId {
        self.eng.monoid(f).empty(self.values())
    }

    /// The declared monoid's fold over the contributions to `f` after
    /// `from` (None: the unit's start) and before `to` (None: me); empty
    /// where `from` or `to` is gone.
    pub fn fold(&mut self, f: Field, from: Option<NodeId>, to: Option<NodeId>) -> Result<ValueId, Stop> {
        let x = self.fold_value(f, from, to, false)?;
        self.record(
            ReadKind::Fold {
                f,
                from,
                to,
                incl: false,
            },
            PathId::WHOLE,
            x,
        );
        Ok(x.unwrap_or_else(|| self.empty(f)))
    }

    /// The fold over the contributions to `f` after `from` (None: the
    /// unit's start) up to and with `to`'s own.
    pub fn fold_through(&mut self, f: Field, from: Option<NodeId>, to: NodeId) -> Result<ValueId, Stop> {
        let x = self.fold_value(f, from, Some(to), true)?;
        self.record(
            ReadKind::Fold {
                f,
                from,
                to: Some(to),
                incl: true,
            },
            PathId::WHOLE,
            x,
        );
        Ok(x.unwrap_or_else(|| self.empty(f)))
    }

    /// The fold over the contributions to `f` that the settling layer's
    /// frontier (`Ctx::set_frontier`) has passed, all of them where it
    /// holds nothing: what of the layer's work an evaluation has behind
    /// it. For [`Operation::ahead`](crate::Operation::ahead): read by a
    /// run, where the frontier stood would be an input of it.
    pub fn fold_behind_frontier(&mut self, f: Field) -> Result<ValueId, Stop> {
        debug_assert!(self.trial, "a run reads where the frontier stands");
        let fr = self.eng.frontier.load(std::sync::atomic::Ordering::Acquire);
        let to = fr.checked_sub(1).map(NodeId::from_raw);
        self.fold(f, None, to.filter(|&n| self.eng.placed_node(n).is_some()))
    }

    /// `fold` through a path.
    pub fn fold_path(
        &mut self,
        f: Field,
        from: Option<NodeId>,
        to: Option<NodeId>,
        p: PathId,
    ) -> Result<Option<ValueId>, Stop> {
        let x = self.fold_value(f, from, to, false)?;
        let y = x.and_then(|x| read::apply_path(self.eng, Some(x), p));
        self.record(
            ReadKind::Fold {
                f,
                from,
                to,
                incl: false,
            },
            p,
            y,
        );
        Ok(y)
    }

    /// The first contribution to `f` after `after` (None: the unit's start),
    /// or None while the next node after it has not committed, or where
    /// `after` is gone.
    pub fn next_contribution(&mut self, f: Field, after: Option<NodeId>) -> Result<Option<(NodeId, ValueId)>, Stop> {
        self.check()?;
        if !self.there(after) {
            return Err(stop());
        }
        self.before_read(f);
        // (the bound's label and the search from it on one layout)
        let Some(n) = read::on_one_layout(self.eng, || {
            self.bound(after)
                .map(|ap| read::next_contribution(self.eng, f, Some(ap), self.me.id))
        }) else {
            self.record(ReadKind::Next { f, after }, PathId::WHOLE, None);
            return Ok(None);
        };
        self.record(ReadKind::Next { f, after }, PathId::WHOLE, next_value(self.eng, &n));
        self.stop_at = if n.item.is_none() { n.stop } else { None };
        Ok(n.item)
    }

    /// The node the last `next_contribution` that answered none stopped
    /// at, one that has not committed yet; None where it met the line's
    /// end (or a gone bound).
    pub fn stopped_at(&self) -> Option<NodeId> {
        self.stop_at
    }

    /// A view on `fold(f, from, to)`, read step by step.
    pub fn view(&mut self, f: Field, from: Option<NodeId>, to: Option<NodeId>) -> Result<View, Stop> {
        let x = self.fold_value(f, from, to, false)?;
        self.views.push(ViewRec {
            kind: ReadKind::Fold {
                f,
                from,
                to,
                incl: false,
            },
            path: PathId::WHOLE,
            value: x,
            epoch: self.ep,
        });
        Ok(View(u32::try_from(self.views.len() - 1).unwrap_or(u32::MAX)))
    }

    /// A view on `fold_through(f, from, to)`.
    pub fn view_through(&mut self, f: Field, from: Option<NodeId>, to: NodeId) -> Result<View, Stop> {
        let x = self.fold_value(f, from, Some(to), true)?;
        self.views.push(ViewRec {
            kind: ReadKind::Fold {
                f,
                from,
                to: Some(to),
                incl: true,
            },
            path: PathId::WHOLE,
            value: x,
            epoch: self.ep,
        });
        Ok(View(u32::try_from(self.views.len() - 1).unwrap_or(u32::MAX)))
    }

    /// A view on `read(f)`.
    pub fn view_field(&mut self, f: Field) -> Result<View, Stop> {
        self.check()?;
        self.before_read(f);
        let r = reaching_at(self.eng, f, self.me.id, false).ok_or_else(stop)?;
        self.note_source(r.by);
        self.views.push(ViewRec {
            kind: ReadKind::Field { f, at: Anchor::Me },
            path: PathId::WHOLE,
            value: r.value,
            epoch: self.ep,
        });
        Ok(View(u32::try_from(self.views.len() - 1).unwrap_or(u32::MAX)))
    }

    fn view_rec(&self, v: View) -> Option<&ViewRec> {
        self.views.get(v.0 as usize)
    }

    /// The view one step further; None where the step does not apply.
    pub fn at(&mut self, v: View, s: Step) -> Option<View> {
        let rec = self.view_rec(v)?;
        let (kind, value, epoch) = (rec.kind, rec.value, rec.epoch);
        let path = self.eng.path_extend(rec.path, s);
        let x = read::step(self.eng, value, s);
        let present = self.eng.path_extend(path, Step::Present);
        let seen = Some(self.eng.values().bool(x.is_some()));
        self.ep = epoch;
        self.record(kind, present, seen);
        x?;
        self.views.push(ViewRec {
            kind,
            path,
            value: x,
            epoch,
        });
        Some(View(u32::try_from(self.views.len() - 1).unwrap_or(u32::MAX)))
    }

    /// The value at one step further, recorded as a read of that path.
    pub fn get(&mut self, v: View, s: Step) -> Option<ValueId> {
        let rec = self.view_rec(v)?;
        let (kind, value, epoch) = (rec.kind, rec.value, rec.epoch);
        let path = self.eng.path_extend(rec.path, s);
        let x = read::step(self.eng, value, s);
        self.ep = epoch;
        self.record(kind, path, x);
        x
    }

    pub fn len(&mut self, v: View) -> Option<u64> {
        let x = self.get(v, Step::Len)?;
        self.eng.values().as_int(x).and_then(|i| u64::try_from(i).ok())
    }

    pub fn has(&mut self, v: View, k: ValueId) -> bool {
        self.get(v, Step::Has(k))
            .and_then(|x| self.eng.values().as_bool(x))
            .unwrap_or(false)
    }

    /// The whole value under the view, recorded as a read of all of it.
    pub fn whole(&mut self, v: View) -> ValueId {
        let Some(rec) = self.view_rec(v) else {
            return ValueId::UNIT;
        };
        let (kind, path, value) = (rec.kind, rec.path, rec.value);
        self.ep = rec.epoch;
        self.record(kind, path, value);
        value.unwrap_or(ValueId::UNIT)
    }

    /// Places a node after me, before my continuation and next sibling;
    /// its index among my placements.
    pub fn child(&mut self, op: OpId, args: Vec<ValueId>) -> usize {
        self.product.placements.push(Placement::Child(op, args));
        self.product.placements.len() - 1
    }

    /// [`Ctx::child`], unless this run placed that very node already (a
    /// second pass of a run over the same text): that placement's index.
    pub fn child_once(&mut self, op: OpId, args: Vec<ValueId>) -> usize {
        let same = self
            .product
            .placements
            .iter()
            .position(|p| matches!(p, Placement::Child(o, a) if *o == op && a[..] == args[..]));
        same.unwrap_or_else(|| self.child(op, args))
    }

    /// Whether this node ran before (its last record stands): a run of
    /// an edit's evaluation on a node the build has, not a node's first.
    pub fn ran_before(&self) -> bool {
        self.last.is_some()
    }

    /// Places a node after me and my children.
    pub fn follow(&mut self, op: OpId, args: Vec<ValueId>) -> usize {
        self.product.placements.push(Placement::Follow(op, args));
        self.product.placements.len() - 1
    }

    /// The brackets my `i`-th placement is filed with until it runs,
    /// where its operation leaves them to its run (`Effect::Pending`):
    /// its text is not its arguments, but I know it (a cut piece's rest,
    /// whose continuation I made). Filed in my commit with my own: a
    /// close my text predicted that moves into the rest leaves the depth
    /// after the rest as it was, and the readers there stand. A guess:
    /// the node's run files what it does.
    pub fn predict_placed_effect(&mut self, i: usize, e: Effect) {
        if e != Effect::Pending && e != Effect::None {
            self.product.place_effects.push((i, e));
        }
    }

    /// Places a node after `at` and its placements.
    pub fn follow_after(&mut self, at: NodeId, op: OpId, args: Vec<ValueId>) -> usize {
        self.there(Some(at));
        self.product.placements.push(Placement::FollowAfter(at, op, args));
        self.product.placements.len() - 1
    }

    /// Places a node after the node my `j`-th placement of this run
    /// stands for, and its placements: a run placing several nodes after
    /// one node elsewhere puts each after the one before, in its order
    /// (`follow_after` puts each right after that node's own children).
    ///
    /// # Panics
    ///
    /// Where `j` is not a placement this run made before.
    pub fn follow_after_placed(&mut self, j: usize, op: OpId, args: Vec<ValueId>) -> usize {
        assert!(
            j < self.product.placements.len(),
            "follow_after_placed({j}): no such placement before"
        );
        self.product.placements.push(Placement::FollowAfterPlaced(j, op, args));
        self.product.placements.len() - 1
    }

    /// Gives my `i`-th placement of this run, one placed after another
    /// node (`follow_after`, `follow_after_placed`), its order among the
    /// nodes others place after that node: it stands after those of a
    /// lower rank and before those of a higher one, wherever each placer
    /// stands and whenever each commits. Unranked (0), it goes right
    /// after that node's children, before every node placed after it
    /// already. A page's finisher ranks by the page's place among the
    /// document's fires, so a finisher placed by a loop node from a start
    /// another one has since moved never stands before the finisher of an
    /// earlier page after the same piece.
    ///
    /// # Panics
    ///
    /// Where `i` is not a placement this run made.
    pub fn rank_placement(&mut self, i: usize, rank: u64) {
        assert!(
            i < self.product.placements.len(),
            "rank_placement({i}): no such placement"
        );
        let r = &mut self.product.ranks;
        if r.len() <= i {
            r.resize(i + 1, 0);
        }
        r[i] = rank;
    }

    /// The output my `i`-th placement had at my last commit, if it has run.
    pub fn placed_output(&mut self, i: usize) -> Option<ValueId> {
        let c = self.last.as_ref().and_then(|r| r.placed.get(i).copied());
        let out = c.and_then(|c| {
            let n = self.eng.node(c);
            (n.state() != State::Gone)
                .then(|| n.run_record().map(|r| r.output))
                .flatten()
        });
        self.record(ReadKind::Placed { i, guess: false }, PathId::WHOLE, out);
        out
    }

    /// The output of the node my `i`-th placement of this run stands for
    /// (my last run's of the same operation and arguments) if it has run,
    /// else `guess`: recorded as seen, so a placement whose first output
    /// is the guess re-asks me for nothing, and one that differs re-asks
    /// me (a loop folding a child's result goes on on its guess).
    pub fn placed_output_or(&mut self, i: usize, guess: ValueId) -> ValueId {
        let out = self.placed_child_output(i);
        let x = out.unwrap_or(guess);
        self.record(ReadKind::Placed { i, guess: true }, PathId::WHOLE, Some(x));
        x
    }

    /// Stops my run, nothing filed, my last run's products standing, and
    /// runs me again at once: a run that finds it went a way its next run
    /// must not (the client noted why, and the run again takes the other).
    pub fn run_again(&mut self) -> Stop {
        self.wait_on = None;
        self.yielded = false;
        stop()
    }

    /// My run goes on on `guess` for the output of the node my `i`-th
    /// placement of this run stands for, whatever output it has now (one
    /// of inputs this run moves: a picture child whose placer hands it
    /// other bindings): recorded as that read of the guess, so my commit,
    /// finding an output that is not the guess, asks me again at once,
    /// and that node's next commit with another asks me again too. With
    /// [`Ctx::placed_output_wait`], a run that goes on without that output
    /// and is never left standing on the guess.
    pub fn placed_output_guessed(&mut self, i: usize, guess: ValueId) {
        self.record(ReadKind::Placed { i, guess: true }, PathId::WHOLE, Some(guess));
    }

    /// [`Ctx::placed_output_or`] through path `p`: the answer of `p` on
    /// the output of the node my `i`-th placement of this run stands for,
    /// if it has run, else on the output `guess` gives (asked only then,
    /// None: no output); recorded as that
    /// answer alone, so a child's output that changes elsewhere than `p`
    /// leaves me standing, and one whose first output answers otherwise
    /// than the guess re-asks me.
    pub fn placed_output_path_or(
        &mut self,
        i: usize,
        p: PathId,
        guess: impl FnOnce(&Self) -> Option<ValueId>,
    ) -> Option<ValueId> {
        let x = match self.placed_child_output(i) {
            Some(o) => read::apply_path(self.eng, Some(o), p),
            None => {
                let g = guess(self);
                read::apply_path(self.eng, g, p)
            }
        };
        self.record(ReadKind::Placed { i, guess: true }, p, x);
        x
    }

    /// The value of `f` at the line's end (`At::Final`, a loop-back), not
    /// recorded: for a guess that a recorded read checks
    /// ([`Ctx::placed_output_path_or`]), never for what a run makes.
    #[must_use]
    pub fn peek_final(&self, f: Field) -> Option<ValueId> {
        read::final_read(self.eng, f).value
    }

    /// The output of my last run's `i`-th placement, if it was a node of
    /// operation `op` that has run: a guess for this run's `i`-th
    /// placement, of `op` too, whose own node has not run (an edited
    /// picture's child, placed anew, `Ctx::placed_output_or`). Not
    /// recorded, a peek.
    #[must_use]
    pub fn last_placed_output(&self, i: usize, op: OpId) -> Option<ValueId> {
        // (no run of mine yet: the output an earlier build's node of this
        // placement's operation and arguments made, docs/spec-seeded-reads.md)
        let Some(last) = self.last.as_ref() else {
            let (pop, args) = self.product.placements.get(i)?.key();
            return (pop == op).then(|| self.eng.seed_of(pop, args)?.output).flatten();
        };
        let c = *last.placed.get(i)?;
        let n = self.eng.node(c);
        (n.op() == op && n.state() != State::Gone)
            .then(|| n.run_record().map(|r| r.output))
            .flatten()
    }

    /// The output of the node my `i`-th placement of this run stands for
    /// (`Ctx::placed_output_or`'s), if it has run: not recorded, a peek.
    /// A run that stops for a placement's output reads it with
    /// [`Ctx::placed_output_wait`], or nothing wakes it when it comes.
    pub fn placed_output_peek(&mut self, i: usize) -> Option<ValueId> {
        self.placed_child_output(i)
    }

    /// [`Ctx::placed_output_peek`] where that node has committed its last
    /// run and nothing has asked it again since (clean, not a guess of a
    /// run in flight): its output is of the inputs it has now. Not
    /// recorded, a peek.
    pub fn placed_output_settled(&mut self, i: usize) -> Option<ValueId> {
        self.placed_child_output(i)?;
        let (op, args) = self.product.placements.get(i)?.key();
        let c = *self.placed_keys.as_ref()?.get(&(op, Arc::from(args)))?;
        let n = self.eng.node(c);
        let r = n.run_record()?;
        (n.state() == State::Clean && !r.provisional).then_some(r.output)
    }

    /// The node my `i`-th placement of this run stands for re-asks me at
    /// its next commit, whatever its output (a loop that stops for a
    /// child's result, not going on on a guess of it, nor on the output
    /// of a run before that child was re-asked). Not a read: nothing
    /// refutes the run by it, and no later run keeps it.
    pub fn placed_output_wait(&mut self, i: usize) {
        if !self.product.waits.contains(&i) {
            self.product.waits.push(i);
        }
    }

    /// How long my longest run that committed took, ns (0: none yet).
    #[must_use]
    pub fn longest_run_ns(&self) -> u64 {
        self.me.full_ns.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// How long the longest committed run of the node my `i`-th placement
    /// stands for took, ns (0: none, or no such node).
    pub fn placed_longest_run_ns(&mut self, i: usize) -> u64 {
        self.placed_node_id(i).map_or(0, |c| {
            self.eng.node(c).full_ns.load(std::sync::atomic::Ordering::Relaxed)
        })
    }

    /// Whether the node my `i`-th placement stands for is to run again
    /// (asked again, not run since): its output is of what it read
    /// before. Not recorded, a peek.
    pub fn placed_pending(&mut self, i: usize) -> bool {
        self.placed_node_id(i).is_some_and(|c| {
            matches!(
                self.eng.node(c).state(),
                crate::node::State::Dirty | crate::node::State::Running | crate::node::State::RunningDirty
            )
        })
    }

    /// I stop for the node my `i`-th placement stands for, which is to run
    /// again on inputs none of which is mine to change
    /// ([`Ctx::placed_pending`], [`Ctx::placed_reads_hold`]), and run when
    /// it commits: nothing filed, my last run's products standing.
    pub fn wait_for_placed(&mut self, i: usize) -> Stop {
        self.wait_on = self.placed_node_id(i);
        self.wait_why = "wait_for_placed";
        stop()
    }

    /// [`Ctx::wait_for_placed`], that node made to run whether or not a
    /// read of its own moved: one that did nothing while no one read its
    /// output ([`Ctx::output_wanted`]).
    pub fn ask_placed(&mut self, i: usize) -> Stop {
        self.ask = true;
        self.wait_for_placed(i)
    }

    /// Whether my placer wants my output: it stopped for it
    /// ([`Ctx::ask_placed`]), or its last run read it. A node whose work
    /// its placer may do itself has nothing to do while it does. Not
    /// recorded: a placer that comes to want the output asks for it.
    #[must_use]
    pub fn output_wanted(&self) -> bool {
        if self.me.wanted.load(std::sync::atomic::Ordering::SeqCst) {
            return true;
        }
        let Some(r) = self
            .me
            .parent
            .and_then(|p| self.eng.placed_node(p))
            .and_then(|p| p.run_record())
        else {
            return true;
        };
        r.reads
            .iter()
            .any(|rd| matches!(*rd.kind(), ReadKind::Placed { i, .. } if r.placed.get(i) == Some(&self.me.id)))
    }

    /// Whether every read the last run of the node my `i`-th placement
    /// stands for made of field `f` gives what it gave with `f` defined
    /// as `x`: the walk my commit of that definition makes would re-ask
    /// it for none of them (a child's reads of the bindings its placer
    /// hands it, which the placer defines anew where only keys the child
    /// never read moved). False where that node has not run, or where a
    /// read of `f` is not a path on its value alone (a derived read,
    /// answered with another field). A names read is passed over
    /// ([`Ctx::read_names`]: whether it holds rests on the list and its
    /// names too): should `x` move it, the walk of my definition asks that
    /// node, and its commit me; answered false on it, I would wait for a
    /// commit that never comes once the list has moved back. Not recorded,
    /// a peek.
    pub fn placed_reads_hold(&mut self, i: usize, f: Field, x: ValueId) -> bool {
        let Some(c) = self.placed_node_id(i) else {
            return false;
        };
        let n = self.eng.node(c);
        let Some(r) = n.run_record() else {
            return false;
        };
        let eng = self.eng;
        let plain = |p: PathId| {
            p == PathId::WHOLE
                || eng
                    .path_steps(p)
                    .is_some_and(|s| !s.iter().any(|x| matches!(x, Step::Derived(_))))
        };
        r.reads.of_field(f).all(|rd| {
            matches!(rd.kind(), ReadKind::Field { .. })
                && (read::is_names(eng, rd.path())
                    || plain(rd.path()) && read::apply_path(eng, Some(x), rd.path()) == rd.seen())
        })
    }

    /// The node my `i`-th placement of this run stands for (my last run's
    /// of the same operation and arguments), if one does.
    fn placed_node_id(&mut self, i: usize) -> Option<NodeId> {
        self.placed_keys_built();
        let (op, args) = self.product.placements.get(i)?.key();
        let c = *self.placed_keys.as_ref()?.get(&(op, Arc::from(args)))?;
        (self.eng.node(c).state() != State::Gone).then_some(c)
    }

    /// Whether my last run placed a node of `op` on `args` that stands
    /// and has run: a placement of it now would have an output to read
    /// ([`Ctx::placed_output_peek`]). Not recorded, a peek, and no
    /// placement.
    pub fn placed_before_ran(&mut self, op: OpId, args: &[ValueId]) -> bool {
        self.placed_keys_built();
        self.placed_keys
            .as_ref()
            .and_then(|m| m.get(&(op, Arc::from(args))))
            .is_some_and(|&c| {
                let n = self.eng.node(c);
                n.state() != State::Gone && n.run_record().is_some()
            })
    }

    /// The run's first look at its last run's placements, before any of
    /// their states or outputs is read (every peek at one goes through
    /// here): each one's [`crate::node::Node::commit_seq`] then, the
    /// placed look a commit of a placement waited for is told apart by
    /// (`commit::commit`'s check of a waited guess).
    fn placed_keys_built(&mut self) {
        if self.placed_keys.is_none() {
            let mut m: FxHashMap<(OpId, Arc<[ValueId]>), NodeId> = FxHashMap::default();
            for &c in self.last.as_ref().map_or(&[][..], |r| &r.placed[..]) {
                if let Some(n) = self.eng.placed_node(c).filter(|n| n.state() != State::Gone) {
                    // (before the state just read is used: a commit after
                    // this load moves it, one before has left its record)
                    self.product
                        .looked
                        .entry(c)
                        .or_insert_with(|| n.commit_seq.load(std::sync::atomic::Ordering::SeqCst));
                    m.entry((n.op(), n.args())).or_insert(c);
                }
            }
            self.placed_keys = Some(m);
        }
    }

    /// The output of the node my `i`-th placement of this run stands for
    /// (my last run's of the same operation and arguments), if it has run.
    fn placed_child_output(&mut self, i: usize) -> Option<ValueId> {
        self.placed_keys_built();
        self.product.placements.get(i).and_then(|p| {
            let (op, args) = p.key();
            let c = *self.placed_keys.as_ref()?.get(&(op, Arc::from(args)))?;
            let n = self.eng.node(c);
            (n.state() != State::Gone)
                .then(|| n.run_record().map(|r| r.output))
                .flatten()
        })
    }

    /// `op` on `args` inline: the output. It reads at my position and its
    /// reads are mine. A run that read nothing is memoised by (op, args);
    /// one that read depends on where it ran, and runs at each caller.
    pub fn apply(&mut self, op: OpId, args: Vec<ValueId>) -> Result<ValueId, Stop> {
        self.check()?;
        let key = (op, args.clone().into_boxed_slice());
        if let Some(&x) = self.eng.memo.read().get(&key) {
            return Ok(x);
        }
        let o = self.eng.op(op).clone();
        let mut sub = if self.trial {
            Ctx::trial(self.eng, self.me)
        } else {
            Ctx::new(self.eng, self.worker, self.me)
        };
        sub.args = args.into();
        let out = o.run(&mut sub)?;
        if sub.product.reads.is_empty() {
            self.eng.memo.write().insert(key, out);
        } else {
            self.product.reads.append(&mut sub.product.reads);
        }
        Ok(out)
    }

    /// Takes my next `n` siblings: they become inert and `following` gives
    /// their (op, args). Pushed siblings only, not placements.
    pub fn claim(&mut self, n: usize) {
        if self.trial {
            self.product.claim = n;
            return;
        }
        self.product.claim = n;
        self.product.claim_all = false;
        if crate::skel::active() {
            return;
        }
        self.me.claim_all.store(false, std::sync::atomic::Ordering::Release);
        crate::commit::apply_claim(self.eng, self.worker, self.me, n);
    }

    /// Claims every text node (`Operation::text`) after this one in its
    /// unit, whatever placed it (not its pushed siblings alone, as `claim`
    /// does): the job is over here (TeX's fatal error, §93: nothing after
    /// it is read). The nodes are inert, their products withdrawn, until a
    /// run of this node claims otherwise; what is not text (the writers
    /// after the text) stays and runs on what was made before. A fatal error in a paper's preamble claimed its one
    /// pushed sibling and left the 11000 pieces of the included files to
    /// run on, 65 times each at ten threads.
    pub fn claim_rest(&mut self) {
        if self.trial {
            (self.product.claim, self.product.claim_all) = (usize::MAX, true);
            return;
        }
        self.product.claim = usize::MAX;
        self.product.claim_all = true;
        if crate::skel::active() {
            return;
        }
        self.me.claim_all.store(true, std::sync::atomic::Ordering::Release);
        crate::commit::apply_claim(self.eng, self.worker, self.me, usize::MAX);
    }

    /// The `i`-th claimed sibling's (op, args).
    pub fn following(&mut self, i: usize) -> Option<(OpId, Vec<ValueId>)> {
        let n = read::following_on(self.eng, self.me, i, &mut self.follow_at);
        let seen = n.as_ref().map(|n| read::text_value(self.eng, n));
        self.record(ReadKind::Following { i }, PathId::WHOLE, seen);
        n.map(|n| (n.op(), n.args().to_vec()))
    }

    /// Whether no `i`-th claimed sibling of operation `op` follows me (none,
    /// or one of another operation): the end of the text `op`'s nodes are
    /// pieces of. Found so, it is a read of that sibling's operation
    /// ([`Ctx::following`] through its op: asked again when a sibling of
    /// `op` comes there, not when another's text is edited); a sibling of
    /// `op` found is no read, as a run that ends before its next sibling
    /// reads nothing of it.
    pub fn ends_before(&mut self, i: usize, op: OpId) -> bool {
        let n = read::following_on(self.eng, self.me, i, &mut self.follow_at);
        if n.as_ref().is_some_and(|n| n.op() == op) {
            return false;
        }
        let path = self.path(&[Step::Index(0)]);
        let seen = read::apply_path(self.eng, n.as_ref().map(|n| read::text_value(self.eng, n)), path);
        self.record(ReadKind::Following { i }, path, seen);
        true
    }

    /// The node of the `i`-th claimed sibling, as the `following(i)`
    /// just made found it (its read recorded there); None otherwise.
    #[must_use]
    pub fn followed(&self, i: usize) -> Option<NodeId> {
        self.follow_at.filter(|x| x.0 == i).map(|x| x.1)
    }

    /// The first node before me on the line that has not committed, or
    /// None when every node before me has run and committed once.
    /// A node found is recorded: the commit files me with it, and its
    /// commit (or its being taken, removed or moved) runs me again. None
    /// is not: a node placed before me later asks nothing of a run that
    /// found the prefix whole. A run that reads
    /// on into what follows it reads a prefix TeX has all of; before
    /// that prefix has run, what the run read of it is a mix of the
    /// definitions some of its nodes have made and others have not.
    pub fn hole_before(&mut self) -> Result<Option<NodeId>, Stop> {
        if crate::skel::active() {
            return Ok(None);
        }
        self.check()?;
        // (a run on its start has the state of the text before it, run or
        // not: `crate::start`)
        if self.start.is_some() {
            return Ok(None);
        }
        let h = read::on_one_layout(self.eng, || read::hole_before(self.eng, self.me));
        if h.is_some() {
            self.record(ReadKind::Hole, PathId::WHOLE, read::hole_value(self.eng, h));
        }
        Ok(h)
    }

    /// The run stopped at a hole before it ([`Ctx::hole_before`]) with
    /// nothing to say yet: what my last run made stands as this run's
    /// ([`Ctx::unchanged`]), filed with this run's reads (the hole among
    /// them), where I have run before; true then. Taken back instead, its
    /// brackets and definitions left the line until the hole filled and
    /// came back with the next run: each such stop a change of every
    /// reader after me (biblatex at -j4: example pieces flipping between
    /// four scopes open and none, each flip a walk of 3.4 M readers, mc
    /// 80562). Not my last run's state: its checkpoints count that run's
    /// reads, which this record does not hold (a run going on from one,
    /// or cut off at one, rested on reads it never checked: csquotes at
    /// -j8, an example environment's body typeset as text, accl 25423).
    /// False on a first run: nothing to keep.
    pub fn keep_last_at_hole(&mut self) -> bool {
        if self.last.is_none() {
            return false;
        }
        self.product.unchanged = true;
        self.product.at_hole = true;
        true
    }

    /// Stops the run until the nearest piece of the text before me asked
    /// again since it committed ([`read::text_to_run_before`]) commits,
    /// when there is one: nothing is filed, my last run's products stand,
    /// and I run again at that commit or at the quiet point. For a run
    /// that would end the job's text at me (a fatal error, which claims
    /// every node after me): made while the text before me is still to
    /// run, the end rests on a guess of that text, and its claim of the
    /// rest took back every node after me and asked their readers again,
    /// to be undone once the text ran (biblatex at -j4, an example piece
    /// cut from its \end reading on to the input's end: one run of 71 s,
    /// 49 s of it the claim's re-asks, mc 80568, 80574). The page layer is
    /// not waited for, nor a piece's first run: a fatal error on a prefix
    /// every piece of which stands ends the job at once, no piece after
    /// it begun.
    pub fn wait_text_before(&mut self) -> Result<(), Stop> {
        if crate::skel::active() {
            return Ok(());
        }
        self.check()?;
        if let Some(x) = read::on_one_layout(self.eng, || read::text_to_run_before(self.eng, self.me)) {
            self.wait_on = Some(x);
            self.wait_why = "wait_text_before";
            return Err(stop());
        }
        Ok(())
    }

    /// At a step of my run (the client's: TeX's every few thousand
    /// commands): where every worker is at work, I am the run of my unit
    /// furthest ahead, and a node of my unit before me waits for a worker
    /// ([`crate::sched::starved_by`]), I give my worker to it: I stop,
    /// nothing filed, my last run's products standing, and run again when
    /// that node commits. A run past a node still to run rests on a guess
    /// of its answer, which may loop where TeX's input does not; so the
    /// earliest work waiting is never kept from a worker by runs on
    /// guesses after it, whatever the speed of the machine.
    pub fn yield_to_prefix(&mut self) -> Result<(), Stop> {
        self.check()?;
        let Some(w) = self.worker.filter(|_| self.start.is_none()) else {
            // (nor one on its start: it rests on nothing of what waits)
            return Ok(());
        };
        if let Some(x) = crate::sched::starved_by(self.eng, w, self.me) {
            self.wait_on = Some(x);
            self.wait_why = "yield_to_prefix";
            self.yielded = true;
            return Err(stop());
        }
        Ok(())
    }

    /// [`Ctx::hole_before`] where the text before me can change what I
    /// read: the first node before me that has not committed and whose
    /// operation may define one of `fields` (`Operation::may_define`),
    /// None where no such node is. A node found is recorded as
    /// `hole_before` records the first hole (its commit, or its being
    /// taken, removed or moved, runs me again, and I look again); None is
    /// not recorded.
    pub fn hole_before_defining(&mut self, fields: &[Field]) -> Result<Option<NodeId>, Stop> {
        if crate::skel::active() {
            return Ok(None);
        }
        self.check()?;
        // (on its start, a run has of the text before it what the start says;
        // left to ask about is what it read of the line all the same, none
        // of it the environment's or the last pass's, which no node before
        // me defines, nor the scope depth, which a definition is not. An
        // `\\input` reads the file's name and size in the environment: held
        // for those, Grail's chapters waited 2 s for the text before them
        // with all they read of it given)
        let line: Vec<Field>;
        let fields = if let Some(s) = self.start.as_ref() {
            let of_line: Vec<Field> = self
                .product
                .reads
                .iter()
                .filter(|rd| !s.answers(self.eng, self.me, rd))
                .filter_map(|rd| match rd.kind() {
                    ReadKind::Field { at: Anchor::Final, .. } => None,
                    ReadKind::Field { f, .. } if *f != self.eng.depth_field => Some(*f),
                    _ => None,
                })
                .collect();
            line = fields.iter().copied().filter(|f| of_line.contains(f)).collect();
            if line.is_empty() {
                return Ok(None);
            }
            &line[..]
        } else {
            fields
        };
        let (h, first) = read::on_one_layout(self.eng, || read::hole_before_defining(self.eng, self.me, fields));
        if h.is_some() {
            self.record(ReadKind::Hole, PathId::WHOLE, read::hole_value(self.eng, first));
        }
        Ok(h)
    }

    /// I stop for node `h`, a node before me that has not committed
    /// ([`Ctx::hole_before`] found it), and run when it commits. With
    /// `nothing_done` (no command of my run done yet) the stop is a wait,
    /// not a run (`Report::waits`): a piece whose first command reads on
    /// into the text after it, run before the text before it.
    pub fn wait_for_hole(&mut self, h: NodeId, nothing_done: bool) -> Stop {
        self.wait_on = Some(h);
        self.wait_why = "wait_for_hole";
        self.waits_only = nothing_done;
        stop()
    }

    /// Where a node before me has not committed and its operation may
    /// define one of `fields` ([`Ctx::hole_before_defining`]): I stop,
    /// nothing filed, and run when it commits. With `nothing_done` (the
    /// run has done nothing yet, its first read the one that waits) the
    /// stop is a wait, not a run (`Report::waits`): a piece run beside
    /// the text before it that reads a name that text defines, at once.
    pub fn wait_for_definer(&mut self, fields: &[Field], nothing_done: bool) -> Result<(), Stop> {
        if crate::skel::active() {
            return Ok(());
        }
        self.check()?;
        // (what my start answers waits for no definer)
        let line: Vec<Field> = fields.iter().copied().filter(|&f| !self.starts_with(f)).collect();
        if line.is_empty() && !fields.is_empty() {
            return Ok(());
        }
        let fields = &line[..];
        let (h, _) = read::on_one_layout(self.eng, || read::hole_before_defining(self.eng, self.me, fields));
        if let Some(x) = h {
            self.wait_on = Some(x);
            self.wait_why = "wait_for_definer";
            if crate::obs::enabled() && std::env::var_os("PHITEX_STANDS_TRACE").is_some() {
                elog!(
                    "definer: node {} (start {}) waits for {} over {}",
                    self.me.id.raw(),
                    self.start.is_some(),
                    x.raw(),
                    fields
                        .iter()
                        .map(|f| self.values().render(f.0))
                        .collect::<Vec<_>>()
                        .join(" ")
                );
            }
            self.waits_only = nothing_done;
            return Err(stop());
        }
        Ok(())
    }

    /// A read of `f` before my run's first command is done (nothing to
    /// throw away): with the first-read wait on (a clean build's
    /// evaluation, [`Engine::set_first_read_wait`]) and more than one
    /// thread, where a node before me in my
    /// unit has not committed and its operation names `f` among what it
    /// may define, the run waits for the nearest such node and runs when
    /// it commits: a wait, not a run (docs/spec-window.md, First reads).
    /// The nodes are found once a run, at its first such read. Only the
    /// order of the runs: a read let through is answered and filed as
    /// before, and a definition that moves it re-asks it.
    pub fn wait_for_first_definer(&mut self, f: Field) -> Result<(), Stop> {
        use std::sync::atomic::Ordering::Acquire;
        if crate::skel::active() {
            return Ok(());
        }
        if !self.eng.first_read_wait.load(Acquire)
            || !self.has_other_threads()
            || self.seen.contains_key(&f)
            || self.starts_with(f)
            || !self.eng.op(self.me.op()).text()
            || self.eng.op(self.me.op()).settles_at_quiet()
        {
            return Ok(());
        }
        let eng = self.eng;
        let me = self.me;
        let holes = self
            .first_definers
            .get_or_insert_with(|| read::on_one_layout(eng, || read::holes_naming_definitions(eng, me)));
        if holes.is_empty() {
            return Ok(());
        }
        let v = eng.values();
        let name = v.as_str(f.0);
        let hit = holes.iter().rev().find(|(_, m)| match m {
            MayDefine::Names(ns) => ns.contains(&f),
            MayDefine::Prefixes(ps) => name
                .as_deref()
                .is_some_and(|n| ps.iter().any(|p| n.starts_with(p.as_str()))),
            MayDefine::Nothing | MayDefine::Any => false,
        });
        if let Some(&(x, _)) = hit {
            eng.window_stats[3].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.wait_on = Some(x);
            self.wait_why = "wait_for_first_definer";
            self.waits_only = true;
            return Err(stop());
        }
        Ok(())
    }

    /// A read of the scope I run in before my run's first command is done
    /// (nothing to throw away): with the speculation window on, where a
    /// node before me in my unit has not committed and its scope brackets
    /// are known only by running it (`Effect::Pending`), the run waits for
    /// the nearest such node, a wait and not a run (docs/spec-window.md,
    /// First reads). Not a node whose brackets its text predicts: the
    /// scopes it opens and closes stand as filed.
    pub fn wait_for_scope_opener(&mut self) -> Result<(), Stop> {
        use std::sync::atomic::Ordering::Acquire;
        if crate::skel::active() {
            return Ok(());
        }
        if !self.eng.window_on.load(Acquire)
            || !self.eng.first_reads_on.load(Acquire)
            || !self.has_other_threads()
            || !self.eng.op(self.me.op()).text()
            || self.eng.op(self.me.op()).settles_at_quiet()
        {
            return Ok(());
        }
        let eng = self.eng;
        let me = self.me;
        if let Some(x) = read::on_one_layout(eng, || read::hole_with_pending_brackets(eng, me)) {
            eng.window_stats[3].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.wait_on = Some(x);
            self.wait_why = "wait_for_scope_opener";
            self.waits_only = true;
            return Err(stop());
        }
        Ok(())
    }

    /// Whether node `n` stands past the settling layer's frontier
    /// ([`Ctx::set_frontier`]). Not a read.
    pub fn past_frontier(&self, n: NodeId) -> bool {
        self.eng.placed_node(n).is_some_and(|x| {
            crate::sched::past_frontier(
                self.eng,
                x,
                self.eng.frontier.load(std::sync::atomic::Ordering::Acquire),
            )
        })
    }

    /// The threads of this evaluation: how far a run may split its own
    /// work. Never for what it makes.
    pub fn threads(&self) -> usize {
        self.worker.map_or(1, |w| w.shared.n)
    }

    /// Whether this evaluation has more than one thread: work done ahead
    /// on a guess can stand beside what it guesses at, not only before it.
    /// Never for what a run makes, only for how far it goes on a guess.
    pub fn has_other_threads(&self) -> bool {
        self.worker.is_some_and(|w| w.shared.n > 1)
    }

    /// Whether a loop-back pass of a clean build went before this one, others
    /// at work beside me.
    #[must_use]
    pub fn after_first_pass(&self) -> bool {
        self.worker
            .is_some_and(|w| w.shared.n > 1 && w.shared.later_passes() > 0)
    }

    /// A guess of my own, of what a node has not made yet, was wrong.
    pub fn guess_missed(&self) {
        let ep = self.me.run_epoch.load(std::sync::atomic::Ordering::Acquire);
        self.me.guess_missed.store(ep, std::sync::atomic::Ordering::Release);
    }

    /// Whether one was in this evaluation ([`Ctx::guess_missed`]).
    #[must_use]
    pub fn guess_was_wrong(&self) -> bool {
        let ep = self.me.run_epoch.load(std::sync::atomic::Ordering::Acquire);
        self.me.guess_missed.load(std::sync::atomic::Ordering::Acquire) == ep
    }

    /// Stops the run until I stand at the committed frontier: every node
    /// before me in my unit has committed in this pass with no re-ask
    /// pending (none to run, again or for the first time, none running or
    /// committing), and the settling layer's frontier is not before me
    /// (`Ctx::set_frontier`: the pages before me fired, their finishers
    /// placed before me). For an effect outside the engine that a run on
    /// a guessed state must never make, though the run is thrown away (a
    /// shell command): made past this point, it is made on the state TeX's
    /// own order has here. Stopped, the run is queued again when the node
    /// waited for commits, or when the frontier passes me; the check is
    /// made again then. A node before me that changes after this (a
    /// loop-back's next pass, an edit) re-asks me through what I read.
    pub fn wait_settled(&mut self) -> Result<(), Stop> {
        use std::sync::atomic::Ordering::Acquire;
        self.check()?;
        // (an effect outside: never on a trial)
        if self.trial {
            return Err(stop());
        }
        let eng = self.eng;
        if let Some(x) = read::on_one_layout(eng, || read::unsettled_before(eng, self.me)) {
            self.wait_on = Some(x);
            self.wait_why = "wait_settled";
            return Err(stop());
        }
        if crate::sched::past_frontier(eng, self.me, eng.frontier.load(Acquire)) {
            self.me.held_settled.store(true, std::sync::atomic::Ordering::Release);
            self.wait_frontier = true;
            return Err(stop());
        }
        // (and what I read before that still stands: a node before me that
        // committed after my read and before this check has settled, and
        // its re-ask finds no read of mine filed yet: the effect was made
        // on the old answer, a run's commit too late to take it back.
        // Stopped, the run begins again, every node before it settled)
        if !self.own_reads_hold() {
            return Err(stop());
        }
        // (and I still stand: a node removed or re-asked meanwhile, its
        // placer's commit placing another or none, has no place, and the
        // scan above finds nothing before a node with none
        // (`read::unsettled_before`): checked after it, as the state moves
        // before the node leaves its segment, a node still standing here
        // stood through the scan. A removed shell child passed, and called
        // the host on the view a refuted run of its placer had handed it,
        // after its placer's later child had made the call on the settled
        // one: shell's a_command_met_before_the_text_settles_runs_once_and_
        // its_output_is_read at -j8, `fakecmd up` called on no `ina.txt`,
        // 37 of 3200 loaded on n11)
        self.check()?;
        Ok(())
    }

    /// Whether [`Ctx::wait_settled`] would let my run go on here: every
    /// node before me settled, the settling layer's frontier past me, and
    /// what I read still standing. Not a read, and no stop: a run that
    /// finds it false can hand the act to a child of its own that waits
    /// for the settled prefix instead (`phitex-tex`'s shell child), and
    /// go on.
    pub fn settled_here(&self) -> bool {
        use std::sync::atomic::Ordering::Acquire;
        if self.trial {
            return false;
        }
        let eng = self.eng;
        read::on_one_layout(eng, || read::unsettled_before(eng, self.me)).is_none()
            && !crate::sched::past_frontier(eng, self.me, eng.frontier.load(Acquire))
            && self.own_reads_hold()
            // (and I still stand, checked last: `wait_settled`'s)
            && self.check().is_ok()
    }

    /// Narrows what I may define, for prediction. Accepted, not used by
    /// this core.
    pub fn narrow(&mut self, _m: MayDefine) {}

    /// My scope brackets, when they are known only by running
    /// (`Operation::effect` gave `Pending`). The commit files them; the
    /// readers after me whose answer moved are re-asked.
    pub fn set_effect(&mut self, e: Effect) {
        self.product.effect = Some(e);
    }

    /// The scope depth I start at: scopes open just before me, my own
    /// closes not applied. Recorded: a bracket before me that changes it
    /// runs me again.
    pub fn depth(&mut self) -> Result<u32, Stop> {
        self.check()?;
        let f = self.eng.depth_field;
        // (never my start's, `Start::has`)
        self.before_read(f);
        let d = if crate::skel::active() {
            crate::skel::depth(self.eng).ok_or_else(stop)?
        } else {
            read::on_one_layout(self.eng, || read::depth_of(self.eng, self.me.id)).ok_or_else(stop)?
        };
        let x = self.eng.values().int(i64::from(d));
        self.record(ReadKind::Field { f, at: Anchor::Me }, PathId::WHOLE, Some(x));
        Ok(d)
    }

    /// Whether a claim took my node while this run was on its way (a
    /// sibling's run claimed it after a worker took it to run). Not a
    /// read.
    pub fn claimed_away(&self) -> bool {
        matches!(self.me.state(), State::Inert | State::RunningInert)
    }

    /// Always true: a run never knows it is final. Side effects belong
    /// after the evaluation, from outputs.
    pub fn is_speculative(&self) -> bool {
        true
    }

    /// The value store's epoch: its instance and the collections it has
    /// made ([`crate::Values::collect`]). An id a client cached at one
    /// epoch is valid while the epoch lasts: one a collection freed is
    /// never handed out again.
    pub fn values_epoch(&self) -> u64 {
        self.eng.values.epoch()
    }

    /// This run told the client something outside the engine (a page
    /// streamed to a viewer as it was made): its record is not taken
    /// again for a later run ([`Ctx::last_run_stands`]'s record before the
    /// last, `RunRecord::may_stand_again`), which would make its output
    /// the node's again and tell nothing. A streamed page that moved and
    /// moved back (a page put in, then the one before it taken out) was
    /// the build's page again, never streamed.
    pub fn told_outside(&mut self) {
        self.product.told = true;
    }

    /// This run publishes nothing new: what my last run defined,
    /// contributed, placed and output stands as it is, and only this
    /// run's reads are filed, so a change to one (a node it stopped at
    /// committing) runs me again. For a run that met what is not there
    /// yet (a stop at a hole) before it could say anything: what it
    /// said before is the best guess until then, and taking it back
    /// would re-ask every reader of it, and remove every placement and
    /// theirs, to put them back once the hole fills. On a first run there
    /// is nothing to keep (a prediction stands as made).
    pub fn unchanged(&mut self) {
        self.product.unchanged = true;
    }

    /// [`Ctx::unchanged`], but this run's own claim stands (none, unless
    /// it claims), not the last run's: what the last run claimed it
    /// decided on what this run could not get. A finisher whose page is
    /// stale keeps what its routine defined on the page before, but not
    /// the claim of the rest a fatal error of that routine made there:
    /// kept, it held the text after the finisher inert, so the page
    /// builder never folded that text again and the page stayed stale
    /// for good, the job ended at that finisher with its hundred errors
    /// in the log (thumbs at -j8: an overview page's routine run on
    /// values not settled yet).
    pub fn unchanged_unclaimed(&mut self) {
        self.product.unchanged = true;
        self.product.own_claim = true;
    }

    /// What this run defines is no decision of its settling layer
    /// (`Operation::settles_at_quiet`) but a step of a serial chain the
    /// text waits on: a changed definition re-asks a reader outside the
    /// layer at once, as it re-asks one inside it, instead of holding the
    /// wake to the next quiet point (docs/spec-settle.md §2). Kept with
    /// the run's record: a run that publishes nothing new
    /// (`Ctx::unchanged`) keeps its last run's.
    pub fn settle_now(&mut self) {
        self.product.settle_now = true;
    }

    /// Stores `state` with this run's record for my next run (`resumed`):
    /// a long loop (the page builder over the whole text) that meets a
    /// hole commits what it has so far, definitions and placements, and
    /// goes on from here when the hole fills, instead of from its start.
    /// The state is a value of mine, no read: nothing re-asks me for it.
    pub fn park(&mut self, state: ValueId) {
        self.product.state = Some(state);
    }

    /// The run stops for the answer to `f` it has not got (a search that
    /// met a contributor not in yet, a definition not made yet): the run
    /// woken by that answer and going on from here (`Ctx::goes_on`) is a
    /// resumption, not a refuted run ([`crate::Report::resumed`]).
    pub fn parked_on(&mut self, f: Field) {
        self.product.parked_on = Some(f);
    }

    /// The run goes on from where my last run stopped and does none of
    /// that run's work again: woken by the answer it parked on
    /// (`Ctx::parked_on`), it is a resumption.
    pub fn goes_on(&mut self) {
        self.goes_on = true;
    }

    /// What my last run stored with `park`, if it did; `None` on a first
    /// run, after a run that stored nothing, and after an edit of my text.
    /// A run that takes it goes on from what the last run read: those
    /// reads are kept with this run's (the ones it reads again replaced),
    /// so a change behind where it resumes still asks it again.
    pub fn resumed(&self) -> Option<ValueId> {
        if crate::skel::active()
            || matches!(self.woken_by(), Some(Cause::Edited))
            || self.me.state_stale.load(std::sync::atomic::Ordering::Acquire)
        {
            return None;
        }
        let st = self.last.as_ref().and_then(|r| r.state);
        if st.is_some() {
            self.product.resumed.set(true);
        }
        st
    }

    /// The state my last run stored with `park`, stale or not, as a value
    /// only: taking it neither goes on from it nor keeps any of that
    /// run's reads (for that, [`Ctx::resumed`]).
    pub fn last_state(&self) -> Option<ValueId> {
        self.last.as_ref().and_then(|r| r.state)
    }

    /// This run does not go on from the state [`Ctx::resumed`] offered
    /// after all: its last run's reads are not kept with its own. A run
    /// that took the state, then met what it must wait for and keeps its
    /// last products standing ([`Ctx::unchanged`]), files only what it
    /// read: keeping the last run's reads, one that moved since woke it
    /// again at each commit of the same wait, with no end.
    pub fn not_resumed(&self) {
        self.product.resumed.set(false);
    }

    /// Whether my last run stored a state with `park` (whatever woke me).
    pub fn last_parked(&self) -> bool {
        self.last.as_ref().is_some_and(|r| r.state.is_some())
    }

    /// A run woken for a read that moved finds every read of my last run
    /// giving what it gave: a run is a function of its reads, so it would
    /// make what that run made, and that run's definitions, contributions,
    /// placements and output stand ([`Ctx::unchanged`]) with its reads
    /// filed again. What moved moved back, a value on the way among the
    /// nodes before this one that re-ran out of order, and nothing is run:
    /// Grail's last pages' routines ran 3.8 s of hyperxmp on such wakes at
    /// -j8 to make what they had made.
    ///
    /// Not for a node whose last run parked on an answer it had not got
    /// (`Ctx::parked_on`: a page loop at a hole, woken to fold on from
    /// where it stopped); one that ran to its end and parked a state only
    /// for a run after an edit to go on from (a text piece's checkpoint)
    /// made that state of its reads as it made the rest (a run that went
    /// on from a state keeps the reads it rests on), and stands with it
    /// (beamer: every frame after a \label typed between two frames ran
    /// again, and its page's finisher, on the empty
    /// `\beamer@framehypertargets` the first frame had set back; 29
    /// frames, 240 ms at -j1). Not for one relocated (its definitions are filed where it stood:
    /// `commit::relocate`), or refuted by its own commit (the state it
    /// parked rests on what moved, though the reads hold now:
    /// `resumed_reread.rs`), or asked for anything but a read (an edit, a
    /// creation, the structure around it). A hole it met is a read like
    /// the others: filled since, it does not hold. The output of that run,
    /// if it stands.
    pub(crate) fn last_run_stands(&mut self) -> Option<ValueId> {
        if !matches!(
            self.woke,
            Some(
                Cause::Changed { .. }
                    | Cause::Range { .. }
                    | Cause::Rebind { .. }
                    | Cause::Output { .. }
                    | Cause::Environment { .. }
            )
        ) || self.me.moved.load(std::sync::atomic::Ordering::Acquire)
            || self.me.refuted.load(std::sync::atomic::Ordering::Acquire)
        {
            return None;
        }
        let r = self.last.as_ref().filter(|r| {
            !r.provisional
                && (r.state.is_none() || self.me.parked_on.lock().is_none())
                && r.made_from(&self.product.text)
        })?;
        let mut memo = crate::node::HoldMemo::default();
        let moved = r.scope_moved(self.eng);
        // (still on its start: what that answers is checked once it is off)
        let (start, me, eng) = (self.start.clone(), self.me, self.eng);
        let answers = |rd: &ReadRec| start.as_ref().is_some_and(|s| s.answers(eng, me, rd));
        if let Some(i) = r.reads.iter().position(|rd| {
            if answers(&rd) {
                !start.as_ref().is_some_and(|s| s.agrees(eng, &rd))
            } else {
                !r.read_holds(eng, me, &rd, moved, &mut memo)
            }
        }) {
            // (the run log: that read's field, who defines it now, and
            // both answers)
            if crate::sched::run_log()
                && let Some(rd) = r.reads.iter().nth(i)
            {
                let v = &self.eng.values;
                let now = crate::read::answer_in(self.eng, self.me, rd.kind(), rd.path(), &mut memo.fold);
                let f = rd.kind().field();
                let by = f
                    .and_then(|f| crate::read::reaching_at(self.eng, f, self.me.id, false))
                    .and_then(|r| r.by);
                let hex = |x: Option<ValueId>| x.map_or(0, ValueId::raw);
                elog!(
                    "refuted: node {} field {} writer {} read {i} of {} seen {:x} now {:x}",
                    self.me.id.raw(),
                    f.and_then(|f| v.as_str(f.0)).unwrap_or_else(|| "-".into()),
                    by.map_or(0, crate::api::NodeId::raw),
                    r.reads.len(),
                    hex(rd.seen()),
                    hex(now)
                );
            }
            // (`PHITEX_STANDS_TRACE`, profile: the first read of the last
            // run that moved, with what it saw and what it would see now)
            if crate::obs::enabled() && std::env::var_os("PHITEX_STANDS_TRACE").is_some() {
                let rd = &r.reads.iter().nth(i).expect("the read found");
                let v = &self.eng.values;
                let now = crate::read::answer_in(self.eng, self.me, rd.kind(), rd.path(), &mut memo.fold);
                let show =
                    |x: Option<ValueId>| x.map_or_else(|| "-".to_owned(), |x| v.render(x).chars().take(200).collect());
                elog!(
                    "stands: node {} woken by {:?} runs: read {i} of {}: {} {:?} seen {} now {}",
                    self.me.id.raw(),
                    self.woke,
                    r.reads.len(),
                    rd.kind().field().map(|f| v.render(f.0)).unwrap_or_default(),
                    *rd.kind(),
                    show(rd.seen()),
                    show(now)
                );
            }
            return self.prior_run_stands();
        }
        let output = r.output;
        // (its reads are the record's, filed as its readers: the commit
        // keeps them where they are, `commit::commit_stood`)
        self.product.stood = Some(r.clone());
        self.product.unchanged = true;
        Some(output)
    }

    /// [`Ctx::last_run_stands`] where my last run's reads moved: the
    /// record that run replaced (`Node::prior`), where every read of it
    /// gives what it gave, is this run's (a run is a function of its
    /// reads), committed as a run's products: its reads filed anew, its
    /// definitions and contributions in place of the last run's. A value
    /// that moved and moved back runs nothing: Grail's citations are
    /// bold question marks in the first pass, numbers in the second and
    /// the third, and the picture after them that loads the bold font
    /// first in the second pass alone ran three times, once a pass, for
    /// the output of its first run (0.65 s at -j1 and at -j8, at the
    /// end of the build).
    fn prior_run_stands(&mut self) -> Option<ValueId> {
        let p = self.me.prior.lock().clone()?;
        if !p.may_stand_again(self.eng) || !p.made_from(&self.product.text) {
            return None;
        }
        let eng = self.eng;
        // (each field's change count before its read is checked, as a
        // run reads it: a change after the check is the commit's to see)
        let epochs: Vec<u64> = p
            .reads
            .iter()
            // (none for what its start answers: the line has yet to be asked,
            // `start::verify`)
            .map(|rd| {
                let start = self.start.as_ref().is_some_and(|s| s.answers(self.eng, self.me, &rd));
                rd.kind()
                    .field()
                    .filter(|_| !start)
                    .map_or(u64::MAX, |f| eng.field_epoch(f))
            })
            .collect();
        let mut memo = crate::node::HoldMemo::default();
        let moved = p.scope_moved(eng);
        if !p.reads.iter().all(
            |rd| match self.start.as_ref().filter(|s| s.answers(eng, self.me, &rd)) {
                Some(s) => s.agrees(eng, &rd),
                None => p.read_holds(eng, self.me, &rd, moved, &mut memo),
            },
        ) {
            return None;
        }
        self.product.reads = p
            .reads
            .iter()
            .zip(epochs)
            .map(|(rd, e)| ReadRec::from_parts(*rd.kind(), rd.path(), false, e, rd.seen_raw()))
            .collect();
        self.product.defs = p.defs.clone();
        self.product.contribs = p.contribs.clone();
        self.product.sources = p.sources.to_vec();
        self.product.effect = Some(p.effect);
        if crate::obs::enabled() && std::env::var_os("PHITEX_STANDS_TRACE").is_some() {
            elog!(
                "stands: node {} woken by {:?}: the record before its last stands ({} reads)",
                self.me.id.raw(),
                self.woke,
                p.reads.len()
            );
        }
        Some(p.output)
    }

    /// Whether this run is on the worker that asks the evaluation's edit
    /// source (`Engine::evaluate_absorbing`): no edit is taken there until
    /// the run ends. (Not the caller's thread: the evaluation runs on a
    /// thread of the engine's own, `Engine::evaluate_with`.)
    #[must_use]
    pub fn asks_edits(&self) -> bool {
        crate::sched::asks_edits()
    }

    /// Whether I ran before in this evaluation (this run is not my first
    /// of it): what my last run left is of this evaluation's inputs, not
    /// of the build before an edit.
    #[must_use]
    pub fn ran_this_evaluation(&self) -> bool {
        self.me.runs.load(std::sync::atomic::Ordering::Relaxed) > 1
    }

    /// The value my last run defined `f` with, if it did (not a read: what
    /// my own last run left, a peek).
    #[must_use]
    pub fn last_def(&self, f: Field) -> Option<ValueId> {
        self.last
            .as_ref()?
            .defs
            .iter()
            .rev()
            .find(|d| d.f == f && d.rel.is_none())
            .map(|d| d.value)
    }

    /// `PHITEX_RESUME_CHECK`: my last run's and this run's reads of `f`
    /// and definitions of it, as one line.
    pub fn reads_of(&self, f: Field) -> String {
        let v = &self.eng.values;
        let show = |rs: &[ReadRec]| -> Vec<String> {
            rs.iter()
                .enumerate()
                .filter(|(_, r)| r.kind().field() == Some(f))
                .map(|(i, r)| format!("#{i} {:?} {:?}", *r.kind(), r.seen().map(|x| v.render(x))))
                .collect()
        };
        let last = self.last.as_ref();
        format!(
            "last run reads {:?} defs {:?}; this run reads {:?} defs {:?}",
            last.map(|r| show(&r.reads.iter().collect::<Vec<_>>()))
                .unwrap_or_default(),
            last.map(|r| r
                .defs
                .iter()
                .filter(|d| d.f == f)
                .map(|d| format!("{:?} {:?} {}", d.loc, d.rel, v.render(d.value)))
                .collect::<Vec<_>>())
                .unwrap_or_default(),
            show(&self.product.reads),
            self.product
                .defs
                .iter()
                .filter(|d| d.f == f)
                .map(|d| format!("{:?} {:?} {}", d.loc, d.rel, v.render(d.value)))
                .collect::<Vec<_>>()
        )
    }

    /// Whether node `a` stands before node `b` on the line (both alive). A
    /// loop resumed after a contribution moved asks whether the mover lies
    /// behind its cursor (then it goes back to the checkpoint before it)
    /// or ahead (then it goes on). Not a read.
    pub fn before(&self, a: NodeId, b: NodeId) -> bool {
        self.there(Some(a)) && self.there(Some(b)) && self.eng.node(a).pos_hint() < self.eng.node(b).pos_hint()
    }

    /// Whether node `n`, where it stands, closes a scope after its reads
    /// and definitions: what it ran in is out of sight from a node after
    /// it. Not a read: a change of a node's brackets re-asks the readers it
    /// reaches past.
    pub fn closes_scope_after(&self, n: NodeId) -> bool {
        self.eng.placed_node(n).is_some_and(|x| {
            let b = x.record().map_or_else(
                || crate::node::unpack_effect(x.effect.load(std::sync::atomic::Ordering::Acquire)).0,
                |r| r.effect.brackets(),
            );
            b.closes > 0 && !b.before
        })
    }

    /// Node `n`'s operation, where it stands (placed, not removed). Not a
    /// read.
    pub fn op_of(&self, n: NodeId) -> Option<OpId> {
        self.eng
            .placed_node(n)
            .filter(|x| x.state() != State::Gone)
            .map(|x| x.op())
    }

    /// Whether the node that placed me has nothing more to commit: clean
    /// on a run of its own (`sched::settled_node`). A node it placed that
    /// reads what that one read after it (a page's finisher, the page's
    /// pieces as they are now) may meet them ahead of it: what its placer
    /// made it from has moved, and its placer, re-asked, runs again and
    /// places it anew or not at all.
    pub fn placer_settled(&self) -> bool {
        self.me.parent.is_none_or(|p| crate::sched::settled_node(self.eng, p))
    }

    /// Stops the run until the node that placed me commits again
    /// ([`Ctx::placer_settled`] false): queued then, or at the quiet point.
    pub fn wait_for_placer(&mut self) -> Stop {
        self.wait_on = self.me.parent;
        self.wait_why = "wait_for_placer";
        stop()
    }

    /// Whether node `n` still stands (placed, not removed): a run about
    /// to place a node after `n` (`follow_after`) asks first. Not a read.
    pub fn alive(&self, n: NodeId) -> bool {
        self.eng.placed_node(n).is_some_and(|x| x.state() != State::Gone)
    }

    /// Why this run was asked for: the cause that marked me dirty (a
    /// definition or contribution I read that moved, with its site; my
    /// creation; an edit). A loop resumes from the checkpoint before the
    /// site. `None` where the engine recorded none.
    pub fn woken_by(&self) -> Option<Cause> {
        self.woke.clone()
    }

    /// Forgets my reads of `f` in this run: the commit records none.
    pub fn unread(&mut self, f: Field) {
        self.seen.remove(&f);
        let mut i = 0;
        let log = &mut self.unread_log;
        self.product.reads.retain(|r| {
            let keep = match r.kind() {
                ReadKind::Field { f: g, .. }
                | ReadKind::Env { f: g }
                | ReadKind::Fold { f: g, .. }
                | ReadKind::Next { f: g, .. } => *g != f,
                ReadKind::Placed { .. } | ReadKind::Following { .. } | ReadKind::Hole => true,
            };
            if keep {
                i += 1;
            } else {
                log.push(i);
            }
            keep
        });
    }

    /// Whether this run's reads so far all still give what they gave,
    /// and no field it read has changed since, even back
    /// (`PHITEX_RESUME_CHECK`: at -j8 a field can move and move back
    /// while a run reads it in two places).
    pub fn own_reads_hold(&self) -> bool {
        let mut memo = crate::read::FoldMemo::new();
        self.product.reads.iter().all(|rd| {
            matches!(rd.kind(), ReadKind::Placed { .. } | ReadKind::Hole)
                || (crate::read::holds(self.eng, self.me, rd, &mut memo)
                    && rd
                        .kind()
                        .field()
                        .is_none_or(|f| rd.epoch == u64::MAX || self.eng.field_epoch(f) == rd.epoch))
        })
    }

    /// A path interned for `read_path` and friends.
    pub fn path(&self, steps: &[Step]) -> PathId {
        self.eng.path(steps)
    }

    /// [`Engine::path_of`].
    pub fn path_of(&self, code: &[crate::StepCode]) -> Option<PathId> {
        self.eng.path_of(code)
    }

    /// The run's periodic check (a client calls it every so much work,
    /// a TeX run every 4096 commands): `Stop` when the run is refuted
    /// (`RunningDirty`); and from its 64th check on, a long run, when one
    /// of its reads so far no longer holds, looked at at every power of
    /// two and at the next check after a re-ask came while it ran
    /// (`sched::mark_stale` leaves a running node to its commit). A run
    /// on what moved may never end (a TeX loop on a stale page or float
    /// state) and so never reach the commit that would refute it, and a
    /// run's first reads are filed nowhere a walk could re-ask it by. A
    /// run whose reads all hold goes on; a short run is left to its
    /// commit, as before.
    pub fn tick(&mut self, _n: u64) -> Result<(), Stop> {
        self.check()?;
        if self.start.is_some() {
            let told = self.me.start_told.swap(0, std::sync::atomic::Ordering::SeqCst);
            if told != 0 && crate::start::ask_at_work(self.eng, self.worker, self.me, &mut self.product.reads, told) {
                self.start = None;
                self.check()?;
            }
        }
        // (what waits behind a run gone long)
        if let Some(w) = self.worker {
            w.offer();
            Worker::add(&w.ticks, 1);
        }
        self.ticks += 1;
        if crate::obs::enabled() && crate::sched::STALLED.load(std::sync::atomic::Ordering::Relaxed) {
            self.tell_stall();
        }
        if let Some(sh) = self.trial_of {
            // (on what moved it would make nothing its turn could take:
            // looked at at every wake of its node, and as that turn comes)
            let wakes = self.me.wakes.load(std::sync::atomic::Ordering::SeqCst);
            let turn = matches!(&*self.me.trial.lock(), crate::node::Trial::Running(true));
            let came = turn && !self.trial_turn;
            if sh.ends()
                || ((wakes != self.trial_wakes || came || (turn && self.ticks.is_power_of_two()))
                    && self.moved_read().is_some())
            {
                self.trial_moved = true;
                return Err(stop());
            }
            (self.trial_wakes, self.trial_turn) = (wakes, turn);
            return Ok(());
        }
        if self.ticks >= LONG_RUN_TICKS
            && (self.ticks.is_power_of_two() || self.me.stale.load(std::sync::atomic::Ordering::Acquire))
        {
            self.recheck()?;
        }
        Ok(())
    }

    /// (`PHITEX_STALL_SECS`, profile) What a run at work when nothing else
    /// moved is at, a few times: its reads so far, which of them do not
    /// hold, where it stands.
    #[cold]
    fn tell_stall(&self) {
        static TOLD: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if TOLD.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= 3 {
            return;
        }
        let v = &self.eng.values;
        let show = |x: Option<ValueId>| x.map_or_else(|| "-".to_owned(), |x| v.render(x).chars().take(160).collect());
        let mut memo = crate::read::FoldMemo::new();
        let mut out = format!(
            "stalled: node {} ticks {} start {} on_start {} reads {} woken by {:?}\n",
            self.me.id.raw(),
            self.ticks,
            self.start.is_some(),
            self.me.on_start.load(std::sync::atomic::Ordering::SeqCst),
            self.product.reads.len(),
            self.woke,
        );
        let mut n = 0;
        for rd in &self.product.reads {
            if n < 40 && !read::holds(self.eng, self.me, rd, &mut memo) {
                n += 1;
                out.push_str(&format!(
                    "  moved: {} {:?} epoch {} seen {} now {}\n",
                    rd.kind().field().map(|f| v.render(f.0)).unwrap_or_default(),
                    *rd.kind(),
                    rd.epoch,
                    show(rd.seen()),
                    show(read::answer(self.eng, self.me, rd.kind(), rd.path())),
                ));
            }
        }
        for rd in self.product.reads.iter().rev().take(12) {
            out.push_str(&format!(
                "  last: {} {:?} seen {}\n",
                rd.kind().field().map(|f| v.render(f.0)).unwrap_or_default(),
                *rd.kind(),
                show(rd.seen())
            ));
        }
        out.push_str(&format!("  {}\n", read::scopes_told(self.eng, self.me.id)));
        eprint!("{out}{}", std::backtrace::Backtrace::force_capture());
    }

    /// [`Ctx::tick`]'s look at the reads: the run marked dirty (for the
    /// re-ask that came, if one) and stopped if one moved.
    #[cold]
    fn recheck(&mut self) -> Result<(), Stop> {
        // (a run on a client's own state waits for nothing, `crate::skel`)
        if crate::skel::active() {
            return Ok(());
        }
        use std::sync::atomic::Ordering;
        self.me.stale.store(false, Ordering::Release);
        let wake = self.me.stale_wake.lock().take();
        let Some(at) = self.moved_read() else {
            return Ok(());
        };
        // (`PHITEX_RUN_LOG`, profile: which read stopped the run)
        if crate::sched::run_log() {
            let rd = &self.product.reads[at];
            elog!(
                "recheck: node {} read {at} of {} moved: {}",
                self.me.id.raw(),
                self.product.reads.len(),
                rd.kind()
                    .field()
                    .map_or_else(|| format!("{:?}", rd.kind()), |f| self.values().render(f.0))
            );
        }
        match wake {
            Some(wake) => {
                crate::sched::mark_dirty_now(self.eng, self.worker, self.me, wake);
            }
            None => {
                let _ = self.me.cas_state(State::Running, State::RunningDirty);
            }
        }
        if let Some(w) = self.worker {
            Worker::add(&w.stopped_stale, 1);
        }
        Err(stop())
    }

    /// The first of the run's reads so far that no longer holds; as the
    /// commit's check, a field no change has counted since it was read
    /// stands, and a sibling's read is left to the commit.
    fn moved_read(&mut self) -> Option<usize> {
        use std::sync::atomic::Ordering;
        let scope_moved =
            read::scoped(self.eng) && self.eng.scope_gen.load(Ordering::Acquire) != self.product.scope_gen;
        let mut memo = crate::read::FoldMemo::new();
        // (a read of a placement's output is of this run's `i`-th placement,
        // which the last run's `i`-th need not be: a pass that placed a
        // child its last run did not (the read-back child after a pass
        // read back inline) reads another node's output there. So the
        // child this placement stands for, by its key, as the read found
        // it: its output now, or none where it has not run (a guess, which
        // its commit checks, `reask_parent`). Read through `holds`, a
        // read moved on every check, the run stopped each time and never
        // committed, and its child never ran: no progress)
        let placed: Vec<usize> = self
            .product
            .reads
            .iter()
            .filter_map(|rd| match *rd.kind() {
                ReadKind::Placed { i, .. } => Some(i),
                _ => None,
            })
            .collect();
        let mut outs: FxHashMap<usize, Option<ValueId>> = FxHashMap::default();
        for i in placed {
            if let std::collections::hash_map::Entry::Vacant(e) = outs.entry(i) {
                e.insert(self.placed_child_output(i));
            }
        }
        // (what its start answers is checked once it is off it)
        let start = self.start.clone().filter(|_| self.me.on_start.load(Ordering::SeqCst));
        self.product.reads.iter().position(|rd| {
            if matches!(rd.kind(), ReadKind::Following { .. }) {
                return false;
            }
            if start.as_ref().is_some_and(|s| s.answers(self.eng, self.me, rd)) {
                return false;
            }
            if let ReadKind::Placed { i, guess } = rd.kind() {
                // (a guess, a child's output not taken (a picture gone on
                // as if empty, its view moved): checked at the commit
                // (`read::holds`), which files the view the child runs on
                // next. Checked here against the output the child made on
                // an older view, it moved on every check: the run stopped
                // before its commit each time, the child never saw the new
                // view, and the run went again for good (lie-hasse's diagram
                // page, a resume stopped 28,096 times, 642 s of a -j1 build
                // that took 539 s before)
                if *guess {
                    return false;
                }
                return match outs.get(i).copied().flatten() {
                    Some(o) => read::apply_path(self.eng, Some(o), rd.path()) != rd.seen(),
                    // (no child of that key has run: a real read of none
                    // saw none)
                    None => rd.seen().is_some(),
                };
            }
            if !scope_moved
                && !matches!(rd.kind(), ReadKind::Next { .. })
                && rd.kind().field().is_some_and(|f| self.eng.field_epoch(f) == rd.epoch)
            {
                return false;
            }
            !crate::read::holds(self.eng, self.me, rd, &mut memo)
        })
    }

    /// The run makes no progress (`why`, the client's measure against
    /// `Limits::stall` and `Limits::memory_bytes`): the `Stop` to return,
    /// and the evaluation ends with `EvalError::Stuck` naming this node.
    pub fn stuck(&mut self, why: String) -> Stop {
        self.stuck = Some(why);
        stop()
    }

    /// The engine's limits (`Engine::set_limits`).
    pub fn limits(&self) -> crate::Limits {
        self.eng.limits()
    }

    /// How long the evaluation running this has been going (`None` for a
    /// run outside one): a run checks `Limits::time` itself, which the
    /// scheduler checks only between runs.
    pub fn elapsed(&self) -> Option<std::time::Duration> {
        self.worker.map(|w| w.shared.t0.elapsed())
    }
}
