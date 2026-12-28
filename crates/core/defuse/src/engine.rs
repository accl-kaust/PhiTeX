//! The engine as the client holds it: units, nodes, the environment,
//! evaluation, edits, reports.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::api::{
    AppendFn, Cause, EditSource, EnvProvider, EvalError, Limits, Monoid, NodeId, NodeInfo, NodeState, OpId, Operation,
    PathId, ProjId, Projection, Rel, Report, Seed, SeedProvider, SeqMonoid, Settled, Step, UnitId,
};
use crate::commit::{self, CommitStats, Predicted, own_write, place_after, settle_predictions, unfile};
use crate::index::{FieldIndex, RangeIndex};
use crate::lock::{Lock, Mx, ns};
use crate::names::NamedId;
use crate::node::{Node, State, Wake};
use crate::order::{GAP, Order, Pos, ROOM_TRIES, SegId, UNIT_SPAN};
use crate::read::{self, answer, apply_path, reaching_at};
use crate::sched::{Pool, Worker, enqueue, mark_dirty};
use crate::segment::Segment;
use crate::table::Table;
use crate::values::{Collected, Field, FxHashMap, FxHashSet, ValueId, Values};

/// A unit's range of the line.
pub(crate) struct Unit {
    pub(crate) start: Pos,
    pub(crate) end: Pos,
    /// The label of the last node pushed, for the next push.
    pub(crate) last: AtomicU64,
}

/// A reader of the environment's value of a field (`Ctx::env`).
#[derive(Clone, Debug)]
pub(crate) struct EnvReader {
    pub(crate) node: NodeId,
    pub(crate) serial: u32,
    pub(crate) path: PathId,
    pub(crate) seen: Option<ValueId>,
}

/// The environment: the values reaching the start of the line, from the
/// client's settings and, on a miss, its provider.
/// Its readers are filed by field with the range readers
/// (`index::RangeIndex`).
pub(crate) struct Env {
    pub(crate) values: Lock<FxHashMap<Field, Option<ValueId>>>,
    pub(crate) provider: Lock<Option<Box<EnvProvider>>>,
    /// The misses being answered by the provider now, by field: the first
    /// asker computes, those asking meanwhile wait for its answer
    /// (`read::env_value`).
    pub(crate) asking: Mx<FxHashMap<Field, Arc<std::sync::OnceLock<Option<ValueId>>>>>,
    /// The changes of `values` that replaced a value so far, counted under
    /// its write lock before it is let go: the threads' copies of the
    /// values are of one count (`read::env_value`).
    pub(crate) changes: AtomicU64,
    /// The fields of `values` the provider answered (on a miss), not the
    /// client's settings: what [`Engine::reask_provided`] asks again
    /// (docs/spec-persisted-graph.md §3.3). Taken under `values`' lock,
    /// after it.
    pub(crate) provided: Lock<FxHashSet<Field>>,
}

pub(crate) struct Paths {
    pub(crate) by_steps: Lock<FxHashMap<Box<[Step]>, PathId>>,
    pub(crate) steps: Table<Box<[Step]>>,
    /// A path one step further, by (path, step): `Ctx::at` and `get`
    /// extend a view's path without a list of its steps.
    pub(crate) ext: Lock<FxHashMap<(PathId, Step), PathId>>,
}

/// Path ids below this are projections' (`PathId::of_proj`).
pub(crate) const PROJ_PATHS: usize = 1024;
/// Nodes `push_many` files in each segment it makes: room for as many again.
const PUSH_RUN: usize = crate::order::SEG_CAP / 2;

/// `Ctx::apply`'s memo: (op, args) -> output.
pub(crate) type Memo = FxHashMap<(OpId, Box<[ValueId]>), ValueId>;

pub(crate) struct Monoids {
    pub(crate) by_field: FxHashMap<Field, Arc<dyn Monoid>>,
    pub(crate) by_prefix: Vec<(String, Arc<dyn Monoid>)>,
    pub(crate) default: Arc<dyn Monoid>,
}

/// Counts an evaluation keeps outside the workers.
#[derive(Default)]
pub(crate) struct Stats {
    pub(crate) nodes_made: AtomicU64,
    pub(crate) edits: AtomicU64,
}

/// Dirty nodes made outside an evaluation, and why: the next one's seed;
/// and what the walks outside did, for its report.
#[derive(Default)]
pub(crate) struct Pending {
    pub(crate) nodes: Vec<NodeId>,
    pub(crate) causes: Vec<(NodeId, Cause)>,
    pub(crate) refuted_by_field: FxHashMap<Field, u64>,
    pub(crate) stats: CommitStats,
}

/// Every method takes `&self`: a mutation is a placement or a mark under a
/// segment's lock, and an edit during an evaluation is just more dirty
/// nodes. Only `evaluate` is exclusive by convention of the client.
pub struct Engine {
    pub(crate) values: Values,
    pub(crate) ops: Table<Arc<dyn Operation>>,
    pub(crate) units: Table<Unit>,
    pub(crate) nodes: Table<Arc<Node>>,
    pub(crate) segs: Table<Arc<Segment>>,
    pub(crate) order: Order,
    /// Segments defining each field; segments contributing to each field;
    /// segments with readers of each field.
    pub(crate) defs: FieldIndex,
    pub(crate) contribs: FieldIndex,
    pub(crate) readers: FieldIndex,
    /// The range readers of each field, by interval.
    pub(crate) ranges: RangeIndex,
    pub(crate) monoids: Lock<Monoids>,
    pub(crate) env: Env,
    pub(crate) paths: Paths,
    pub(crate) projections: Table<Projection>,
    /// A projection's answer where the field has no value
    /// ([`Engine::register_projection_with_none`]); none: none.
    pub(crate) proj_none: Lock<FxHashMap<ProjId, ValueId>>,
    /// The client's append for [`Rel::Append`] ([`Engine::set_append`]).
    append: std::sync::OnceLock<AppendFn>,
    /// Relations each operation has made: (op, field) -> c (`commit::learn_shape`).
    pub(crate) shapes: Lock<FxHashMap<(OpId, Field), i64>>,
    pub(crate) shapes_n: AtomicUsize,
    /// `Ctx::apply`'s memo.
    pub(crate) memo: Lock<Memo>,
    pub(crate) marked: Lock<FxHashSet<NodeId>>,
    pub(crate) marked_n: AtomicUsize,
    pub(crate) settled: Mx<Vec<Settled>>,
    pub(crate) limits: Lock<Limits>,
    pub(crate) version: AtomicU64,
    pub(crate) stats: Stats,
    pub(crate) pending: Mx<Pending>,
    /// Evaluations so far: the epoch a node's run count belongs to.
    pub(crate) epoch: AtomicU64,
    pub(crate) t0: Instant,
    /// The last node to commit in the last evaluation.
    pub(crate) last_commit: AtomicU64,
    /// The nodes the line's searches stepped over (`read::next_contribution`,
    /// `read::following_on`) since the last evaluation's report took them
    /// ([`Report::scanned`]).
    pub(crate) scanned: AtomicU64,
    /// Commits under way now, and the most at once in this evaluation
    /// ([`Report::commits_at_once`]).
    pub(crate) committing: AtomicU64,
    pub(crate) commit_peak: AtomicU64,
    /// The last evaluation's report, for the chain queries.
    pub(crate) last_report: Mx<Option<Report>>,
    /// A change count per field bucket ([`Engine::field_epoch`]): a run's
    /// read whose bucket did not move by its commit needs no second look.
    pub(crate) field_epochs: Box<[AtomicU64]>,
    /// Reader records filed by runs no longer their node's last (a run
    /// committed after them, the node gone), since the last sweep; and
    /// the records the last sweep left ([`Engine::sweep_begin`]).
    pub(crate) stale_reads: AtomicU64,
    /// Predictions a commit replaced with another value or depth: the
    /// node, the field, the predicted value and depth. Judged when the
    /// evaluation ends against what the node finally defines there
    /// (`Engine::judge_predictions`): a run that read stale inputs and is
    /// run again is a rerun, not a wrong prediction.
    pub(crate) pred_pending: Mx<Vec<(NodeId, Field, ValueId, u16)>>,
    pub(crate) swept_left: AtomicU64,
    /// The segments a sweep begun at a pass has yet to come to, and what it
    /// has dropped ([`Engine::sweep_begin`]).
    pub(crate) to_sweep: Mx<Vec<SegId>>,
    pub(crate) swept: AtomicU64,
    /// Counts the changes of any node's brackets: a chain of open scopes
    /// cached at an older count is stale (`read::chain_start`), and a run
    /// that began before one checks every read at its commit.
    pub(crate) scope_gen: AtomicU64,
    /// Counts the nodes relocated (`commit::relocate`): a read anchored
    /// at a node made before one may answer otherwise with no change of
    /// its field counted ([`crate::node::RunRecord::read_holds`]).
    pub(crate) moves_gen: AtomicU64,
    /// A count of the changes to the line's order and its siblings'
    /// texts and claims (`Engine::structure_changed`): a run's reads of
    /// its siblings (`ReadKind::Following`, `Next`, `Hole`) made before
    /// one may name another sibling now. Moved (SeqCst) after the change
    /// is made and before the change's own re-asks read a node's record
    /// (`commit::check_pullers`, a removed sibling's claimer); a commit
    /// files its sibling reads with the nodes they passed
    /// (`commit::file_pullers`, each under that node's lock) and then reads
    /// the count (SeqCst, step 6). So either the re-ask finds the read
    /// filed and checks it, or the commit sees the count moved and checks
    /// those reads again, kept ones too.
    pub(crate) struct_gen: AtomicU64,
    /// Nodes with brackets filed: none, and no scope is walked.
    pub(crate) bracket_nodes: AtomicUsize,
    /// The field a read of the scope depth is recorded under
    /// (`Ctx::depth`): its readers are re-asked with the rest after a
    /// changed bracket.
    pub(crate) depth_field: Field,
    /// Some `At::Final` reader was ever filed.
    pub(crate) has_finals: std::sync::atomic::AtomicBool,
    /// Wakes held to the next quiet point (`sched::hold_wake`): a reader
    /// re-asked by a change a settling operation's node made.
    pub(crate) held: crate::lock::Mx<Vec<(NodeId, crate::node::Wake)>>,
    /// The fields a settling operation's node defined or was predicted to
    /// define (`Operation::settles_at_quiet`), as a bit set by hash
    /// (`Engine::settle_marked`): a reader of one past the settling
    /// layer's frontier waits for it (`Ctx::set_frontier`).
    pub(crate) settle_marks: Box<[AtomicU64]>,
    /// The same fields exactly, for a field whose bit is set: a bit is a
    /// hash's, which another field's may share (amsldoc -j8: `\@@par`,
    /// `\toks@` and `\check@nocorr@`, which no routine defines, read by
    /// every paragraph, held past the frontier as if one did, 620 of the
    /// 1000 reads held).
    pub(crate) settle_exact: Lock<crate::FxHashSet<Field>>,
    /// The settling layer's frontier (`Ctx::set_frontier`): the raw id
    /// of the node past which it may yet place nodes, plus one; 0, none
    /// (no reader waits).
    pub(crate) frontier: AtomicU64,
    /// The nodes whose last commit moved a later node's read of their
    /// chain (`Node::moves`), and how many. A hint for the order of runs.
    pub(crate) movers: crate::lock::Mx<crate::values::FxHashSet<NodeId>>,
    pub(crate) movers_n: AtomicU64,
    /// The nodes an edit asked to run again that have not committed since
    /// (`Node::edited`), and how many: a node that has never run waits for
    /// the last of them before it (`sched::hold_for`).
    pub(crate) edited: crate::lock::Mx<crate::values::FxHashSet<NodeId>>,
    pub(crate) edited_n: AtomicU64,
    /// An evaluation has ended: there is a last run's graph to order the
    /// next one's runs by (`sched::work`).
    pub(crate) holds_on: std::sync::atomic::AtomicBool,
    pub(crate) rerun_holds: std::sync::atomic::AtomicBool,
    pub(crate) created_movers: std::sync::atomic::AtomicBool,
    /// The evaluation runs every node anew on what the last one left
    /// ([`Engine::rerun_all`]): no node's first run rests on its record.
    pub(crate) anew: AtomicBool,
    /// The nodes on predicted start states ([`crate::start`]).
    pub(crate) front: crate::start::Front,
    /// Its text is not held at the settling layer's frontier
    /// (`PHITEX_ANEW_HOLD=1`, a measure: it is).
    pub(crate) anew_free: AtomicBool,
    /// The payload past which the store is next collected, as the last
    /// collection left it (twice what stood after it): an evaluation goes
    /// on from it, or each would collect again what the last one kept.
    pub(crate) collect_mark: AtomicU64,
    /// The node that set the frontier, its raw id plus one: a stop of its
    /// that moves on moves the frontier with it (`commit::reask_range`).
    pub(crate) frontier_by: AtomicU64,
    /// Counts the frontier's moves other than a wake's move back and its
    /// undoing (`sched::frontier_back`, `sched::frontier_restore`).
    pub(crate) frontier_gen: AtomicU64,
    /// (`PHITEX_TEX_TIME`) Reads by readers outside the settling layer of
    /// a field it defines held past its frontier (`Ctx::set_frontier`).
    pub(crate) frontier_held: AtomicU64,
    /// The speculation window (docs/spec-window.md): on for this
    /// evaluation (`Engine::set_spec_window`), its width in places past the
    /// frontier, whether a run ahead was refuted since the frontier last
    /// moved on, and its measures (reads held by it, halvings, doublings).
    pub(crate) window_on: AtomicBool,
    /// The nodes holding fields their commit did not walk
    /// (`Node::unwalked`), walked at the latest when the line is quiet.
    pub(crate) unwalked: crate::lock::Mx<Vec<NodeId>>,
    /// The quiet points so far (`sched::run_worker`): a run's wave
    /// (`Node::run_began`), a count, exact where clocks tie or skew.
    pub(crate) quiets: AtomicU64,
    pub(crate) window: AtomicU64,
    pub(crate) window_missed: AtomicBool,
    /// The width at which the runs the window held were last looked at.
    pub(crate) window_released: AtomicU64,
    /// (measures, `PHITEX_FIRST_READS=0`, `PHITEX_WINDOW_WAVE=1`) the
    /// first-read wait on, and the window narrowed only by a node's second
    /// refutation by the layer.
    pub(crate) first_reads_on: AtomicBool,
    /// The first-read wait on for this evaluation
    /// ([`Engine::set_first_read_wait`], `Ctx::wait_for_first_definer`).
    pub(crate) first_read_wait: AtomicBool,
    pub(crate) window_wave: AtomicBool,
    /// (`PHITEX_WINDOW_CHAINS=0`, a measure) a clean build's run again
    /// waits for its moving sources (`sched::hold_for`).
    pub(crate) window_chains: AtomicBool,
    /// (`PHITEX_WINDOW_AIMD=0`, `PHITEX_WINDOW_FLOOR`, measures) the
    /// window grown a place at a time once the layer refuted a run ahead;
    /// its narrowest; the runs ahead in since it last grew.
    pub(crate) window_aimd: AtomicBool,
    pub(crate) window_floor: AtomicU64,
    pub(crate) window_acks: AtomicU64,
    /// (`PHITEX_WINDOW_PIN=1`, a measure) no growth once exchanged.
    pub(crate) window_pin: AtomicBool,
    pub(crate) window_stats: [AtomicU64; 4],
    /// Counts the rebalances (`order::Order::rebalance`): a range reader
    /// whose span was found before one is filed again with its span now.
    pub(crate) layout_gen: AtomicU64,
    /// A panic outside a run cut a commit or a walk short
    /// (`sched::work_caught`): the next evaluation checks the line first
    /// (`Engine::repair_line`).
    pub(crate) repair: std::sync::atomic::AtomicBool,
    /// The evaluations running, with [`COLLECTING`] while a collection
    /// runs: neither begins during the other (a task reads a list without
    /// a pin, `values::TaskGuard`).
    pub(crate) busy: AtomicU64,
    /// Counts the builds the loop-back passes are counted in
    /// (`sched::allow_final_rerun`): each evaluation, and each edit taken
    /// during one (`sched::absorb`), a document of its own.
    pub(crate) final_gen: AtomicU64,
    /// Held (shared) by what makes values beside the workers
    /// ([`Engine::beside`]), and alone by a collection.
    beside: std::sync::RwLock<()>,
    /// (A test's) the node queued again whenever it is taken, plus one.
    #[cfg(test)]
    pub(crate) again: AtomicU64,
    /// The nodes a move is taking along now (`commit::relocate`).
    pub(crate) on_move: crate::commit::OnMove,
    /// A test's hook into `relocate` ([`Engine::set_move_hook`]).
    pub(crate) move_hook: std::sync::OnceLock<MoveHook>,
    /// The seeds of an earlier build (docs/spec-seeded-reads.md), asked
    /// by key for each node made while given ([`Engine::set_seeds`]);
    /// `seeds_on` whether any are.
    pub(crate) seeds: Lock<Option<Arc<SeedProvider>>>,
    pub(crate) seeds_on: AtomicBool,
    /// The prefixes of the fields no seed carries (`Engine::set_unseeded`).
    pub(crate) unseeded: Lock<Vec<String>>,
}

/// A test's hook into a relocation (`commit::relocate`), called with the
/// point it is at ("lift": about to lift a node of the moved subtree but
/// the moved node; "done": at its end), the placer and the node.
pub type MoveHook = Box<dyn Fn(&'static str, NodeId, NodeId) + Send + Sync>;

/// The buckets of [`Engine::field_epochs`].
const EPOCH_BUCKETS: usize = 4096;

/// The words of `Engine::settle_marks` (65 536 bits).
const SETTLE_MARK_WORDS: usize = 1024;

/// A field's bit in `Engine::settle_marks`.
fn settle_bit(f: Field) -> (usize, u64) {
    let h = f.0.raw().wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 48;
    #[allow(clippy::cast_possible_truncation, reason = "16 bits")]
    ((h >> 6) as usize % SETTLE_MARK_WORDS, 1 << (h & 63))
}

impl Default for Engine {
    fn default() -> Self {
        Engine::new()
    }
}

/// [`Engine::busy`]'s bit for a collection running.
pub(crate) const COLLECTING: u64 = 1 << 63;

/// Takes `.1` back from [`Engine::busy`] as it drops (an unwind as well).
struct Unbusy<'a>(&'a AtomicU64, u64);

impl Drop for Unbusy<'_> {
    fn drop(&mut self) {
        if self.1 == COLLECTING {
            self.0.fetch_and(!COLLECTING, Ordering::SeqCst);
        } else {
            self.0.fetch_sub(self.1, Ordering::SeqCst);
        }
    }
}

thread_local! {
    /// This thread runs evaluations with the engine's stack (its
    /// evaluation thread): an evaluation begun here needs no thread of
    /// its own.
    static ENGINE_STACK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

impl Engine {
    /// Marks `f` as defined by a settling operation's node
    /// (`Engine::settle_marks`).
    pub(crate) fn mark_settled(&self, f: Field) {
        let (w, b) = settle_bit(f);
        if self.settle_marks[w].load(Ordering::Relaxed) & b != 0 && self.settle_exact.read().contains(&f) {
            return;
        }
        // (the field first, then its bit: a reader that sees the bit finds
        // the field)
        self.settle_exact.write().insert(f);
        self.settle_marks[w].fetch_or(b, Ordering::Release);
    }

    /// The first-read wait on or off for the evaluations to come
    /// (`Ctx::wait_for_first_definer`, docs/spec-window.md, First reads):
    /// on for a clean build's evaluation, the window on or not. Off
    /// (`PHITEX_FIRST_READS=0`, a measure) the pieces made at once read
    /// what the text before them defines before it commits, and each runs
    /// again as many times as the scheduling let it start early: para400
    /// at -j16 ran 1.0 to 1.67 runs a node by the machine's load (the
    /// census, mc 87739), the rest of `\hsize=6in`'s readers thrown away.
    pub fn set_first_read_wait(&self, on: bool) {
        self.first_read_wait.store(
            on && std::env::var("PHITEX_FIRST_READS").map_or(true, |x| x != "0"),
            Ordering::Release,
        );
    }

    /// The speculation window on or off for the evaluations to come
    /// (docs/spec-window.md): on, its width measured from its start.
    pub fn set_spec_window(&self, on: bool) {
        self.window_on.store(on, Ordering::Release);
        // (`PHITEX_WINDOW_START`, measure: another first width)
        let start = std::env::var("PHITEX_WINDOW_START")
            .ok()
            .and_then(|x| x.parse().ok())
            .unwrap_or(crate::sched::WINDOW_START);
        self.window.store(start, Ordering::Release);
        self.window_released.store(start, Ordering::Release);
        self.window_missed.store(false, Ordering::Release);
        self.first_reads_on.store(
            std::env::var("PHITEX_FIRST_READS").map_or(true, |x| x != "0"),
            Ordering::Release,
        );
        self.window_wave.store(
            std::env::var("PHITEX_WINDOW_WAVE").is_ok_and(|x| x == "1"),
            Ordering::Release,
        );
        self.window_aimd.store(
            std::env::var("PHITEX_WINDOW_AIMD").map_or(true, |x| x != "0"),
            Ordering::Release,
        );
        self.window_floor.store(
            std::env::var("PHITEX_WINDOW_FLOOR")
                .ok()
                .and_then(|x| x.parse().ok())
                .unwrap_or(1),
            Ordering::Release,
        );
        self.window_acks.store(0, Ordering::Release);
        self.window_pin.store(
            std::env::var("PHITEX_WINDOW_PIN").is_ok_and(|x| x == "1"),
            Ordering::Release,
        );
        self.window_chains.store(
            std::env::var("PHITEX_WINDOW_CHAINS").map_or(true, |x| x != "0"),
            Ordering::Release,
        );
        for s in &self.window_stats {
            s.store(0, Ordering::Release);
        }
    }

    /// (`PHITEX_TEX_TIME`) The speculation window's width now, the runs it
    /// held, its halvings and its doublings, and the first reads that
    /// waited for a definer before them (`Ctx::wait_for_first_definer`).
    pub fn window_stats(&self) -> (u64, u64, u64, u64, u64) {
        (
            self.window.load(Ordering::Relaxed),
            self.window_stats[0].load(Ordering::Relaxed),
            self.window_stats[1].load(Ordering::Relaxed),
            self.window_stats[2].load(Ordering::Relaxed),
            self.window_stats[3].load(Ordering::Relaxed),
        )
    }

    /// (`PHITEX_TEX_TIME`) `Engine::frontier_held`.
    pub fn frontier_held(&self) -> u64 {
        self.frontier_held.load(Ordering::Relaxed)
    }

    /// Whether `f` may be defined by a settling operation's node: its bit,
    /// then, set, the field itself (another field's bit may be the same).
    pub(crate) fn settle_marked(&self, f: Field) -> bool {
        let (w, b) = settle_bit(f);
        self.settle_marks[w].load(Ordering::Acquire) & b != 0 && self.settle_exact.read().contains(&f)
    }

    /// A bracket changed: a new scope count.
    /// A new scope epoch: the epoch it begins.
    /// How many times a node's brackets changed so far.
    #[must_use]
    pub fn scope_changes(&self) -> u64 {
        self.scope_gen.load(Ordering::Acquire)
    }

    /// The line's order, a sibling's text or a claim changed
    /// ([`Engine::struct_gen`]).
    pub(crate) fn structure_changed(&self) {
        self.struct_gen.fetch_add(1, Ordering::SeqCst);
        crate::obs::im_changed(crate::obs::IM_STRUCTURE);
    }

    pub(crate) fn scope_changed(&self) -> u64 {
        self.scope_gen.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub fn new() -> Engine {
        let paths = Paths {
            by_steps: Lock::new(FxHashMap::default()),
            steps: Table::new(),
            ext: Lock::new(FxHashMap::default()),
        };
        {
            let mut by = paths.by_steps.write();
            let empty: Box<[Step]> = Box::new([]);
            paths.steps.push(empty.clone());
            by.insert(empty, PathId::WHOLE);
            for i in 1..PROJ_PATHS {
                let steps: Box<[Step]> = Box::new([Step::Proj(ProjId(u16::try_from(i).unwrap_or(u16::MAX)))]);
                paths.steps.push(steps.clone());
                by.insert(steps, PathId(u32::try_from(i).unwrap_or(u32::MAX)));
            }
        }
        let projections = Table::new();
        projections.push(Arc::new(|x: ValueId, _: &Values| x) as Projection);
        projections.push(read::builtin_projection(ProjId::IS_EMPTY).expect("the built-in projection"));
        let values = Values::new();
        let depth_field = values.field("\u{0}depth");
        Engine {
            field_epochs: (0..EPOCH_BUCKETS).map(|_| AtomicU64::new(0)).collect(),
            stale_reads: AtomicU64::new(0),
            pred_pending: Mx::new(Vec::new()),
            swept_left: AtomicU64::new(0),
            to_sweep: Mx::new(Vec::new()),
            swept: AtomicU64::new(0),
            scope_gen: AtomicU64::new(1),
            moves_gen: AtomicU64::new(1),
            struct_gen: AtomicU64::new(1),
            bracket_nodes: AtomicUsize::new(0),
            depth_field,
            has_finals: std::sync::atomic::AtomicBool::new(false),
            held: crate::lock::Mx::new(Vec::new()),
            settle_marks: (0..SETTLE_MARK_WORDS).map(|_| AtomicU64::new(0)).collect(),
            settle_exact: Lock::new(crate::FxHashSet::default()),
            frontier: AtomicU64::new(0),
            movers: crate::lock::Mx::new(crate::values::FxHashSet::default()),
            movers_n: AtomicU64::new(0),
            edited: crate::lock::Mx::new(crate::values::FxHashSet::default()),
            edited_n: AtomicU64::new(0),
            holds_on: std::sync::atomic::AtomicBool::new(false),
            rerun_holds: std::sync::atomic::AtomicBool::new(false),
            created_movers: std::sync::atomic::AtomicBool::new(false),
            anew: AtomicBool::new(false),
            front: crate::start::Front::new(),
            anew_free: AtomicBool::new(false),
            collect_mark: AtomicU64::new(0),
            frontier_by: AtomicU64::new(0),
            frontier_gen: AtomicU64::new(0),
            frontier_held: AtomicU64::new(0),
            window_on: AtomicBool::new(false),
            unwalked: crate::lock::Mx::new(Vec::new()),
            quiets: AtomicU64::new(0),
            window: AtomicU64::new(crate::sched::WINDOW_START),
            window_missed: AtomicBool::new(false),
            window_released: AtomicU64::new(0),
            first_reads_on: AtomicBool::new(true),
            first_read_wait: AtomicBool::new(false),
            window_wave: AtomicBool::new(false),
            window_chains: AtomicBool::new(true),
            window_aimd: AtomicBool::new(true),
            window_floor: AtomicU64::new(1),
            window_acks: AtomicU64::new(0),
            window_pin: AtomicBool::new(false),
            window_stats: [const { AtomicU64::new(0) }; 4],
            layout_gen: AtomicU64::new(0),
            repair: std::sync::atomic::AtomicBool::new(false),
            busy: AtomicU64::new(0),
            final_gen: AtomicU64::new(0),
            seeds: Lock::new(None),
            seeds_on: AtomicBool::new(false),
            unseeded: Lock::new(Vec::new()),
            values,
            ops: Table::new(),
            units: Table::new(),
            nodes: Table::new(),
            segs: Table::new(),
            order: Order::new(),
            defs: FieldIndex::new(),
            contribs: FieldIndex::new(),
            readers: FieldIndex::new(),
            ranges: RangeIndex::new(),
            monoids: Lock::new(Monoids {
                by_field: FxHashMap::default(),
                by_prefix: Vec::new(),
                default: Arc::new(SeqMonoid),
            }),
            env: Env {
                values: Lock::new(FxHashMap::default()),
                provider: Lock::new(None),
                asking: Mx::new(FxHashMap::default()),
                changes: AtomicU64::new(0),
                provided: Lock::new(FxHashSet::default()),
            },
            paths,
            projections,
            proj_none: Lock::new(FxHashMap::default()),
            append: std::sync::OnceLock::new(),
            shapes: Lock::new(FxHashMap::default()),
            shapes_n: AtomicUsize::new(0),
            memo: Lock::new(FxHashMap::default()),
            marked: Lock::new(FxHashSet::default()),
            marked_n: AtomicUsize::new(0),
            settled: Mx::new(Vec::new()),
            limits: Lock::new(Limits::default()),
            version: AtomicU64::new(0),
            stats: Stats::default(),
            pending: Mx::new(Pending::default()),
            epoch: AtomicU64::new(0),
            t0: Instant::now(),
            last_commit: AtomicU64::new(u64::MAX),
            scanned: AtomicU64::new(0),
            committing: AtomicU64::new(0),
            commit_peak: AtomicU64::new(0),
            last_report: Mx::new(None),
            beside: std::sync::RwLock::new(()),
            #[cfg(test)]
            again: AtomicU64::new(0),
            on_move: crate::commit::OnMove::new(),
            move_hook: std::sync::OnceLock::new(),
        }
    }

    /// Sets the hook a relocation calls at its points ([`MoveHook`]):
    /// for tests that hold one at a point while another commit goes on.
    #[doc(hidden)]
    pub fn set_move_hook(&self, f: MoveHook) {
        let _ = self.move_hook.set(f);
    }

    pub fn values(&self) -> &Values {
        &self.values
    }

    pub(crate) fn node(&self, id: NodeId) -> &Arc<Node> {
        self.nodes
            .get(usize::try_from(id.raw()).unwrap_or(usize::MAX))
            .expect("a node of this engine")
    }

    /// A node, None while it is not on the line yet: a commit's record
    /// names the placements it puts after other nodes (`place_after`)
    /// before they are placed.
    pub(crate) fn placed_node(&self, id: NodeId) -> Option<&Arc<Node>> {
        self.nodes.get(usize::try_from(id.raw()).unwrap_or(usize::MAX))
    }

    /// Node `id` where it is on the line or has been: not one made and yet to be
    /// placed for the first time. (Nobody knows the id of such a one but its
    /// placer, and a run whose start names it.)
    pub(crate) fn on_line(&self, id: NodeId) -> Option<&Arc<Node>> {
        // (one on the move has no label either, and has been lifted)
        self.placed_node(id)
            .filter(|n| n.pos_hint() != Pos(0) || n.lifts.load(Ordering::Acquire) > 0)
    }

    /// Segment `id`; met by a read on one layout (`read::on_one_layout`).
    pub(crate) fn seg(&self, id: SegId) -> &Arc<Segment> {
        let s = self.seg_unmet(id);
        read::met(s);
        s
    }

    /// Segment `id`, not met by the read on one layout asking.
    pub(crate) fn seg_unmet(&self, id: SegId) -> &Arc<Segment> {
        loop {
            if let Some(s) = self.segs.get(id.0 as usize) {
                return s;
            }
            std::hint::spin_loop();
        }
    }

    /// The segment whose range holds `p` now, or the last before `p`
    /// where `p` is in no segment's (a gap, past the last unit's end);
    /// None before the first.
    pub(crate) fn seg_for_pos(&self, p: Pos) -> Option<&Arc<Segment>> {
        loop {
            let sid = self.order.at_or_after(p)?;
            let s = self.seg(sid);
            {
                // (a split moves the order under the segment's lock: the
                // same segment again is no split under way)
                let inner = s.inner.read();
                if p < inner.hi || self.order.at_or_after(p) == Some(sid) {
                    return Some(s);
                }
            }
            std::hint::spin_loop();
        }
    }

    pub(crate) fn op(&self, id: OpId) -> &Arc<dyn Operation> {
        self.ops.get(id.0 as usize).expect("an operation of this engine")
    }

    pub(crate) fn unit(&self, id: UnitId) -> &Unit {
        self.units.get(id.0 as usize).expect("a unit of this engine")
    }

    pub(crate) fn now_ns(&self) -> u64 {
        ns(self.t0)
    }

    pub(crate) fn monoid(&self, f: Field) -> Arc<dyn Monoid> {
        let m = self.monoids.read();
        if let Some(x) = m.by_field.get(&f) {
            return x.clone();
        }
        if !m.by_prefix.is_empty()
            && let Some(x) = self
                .values
                .with_str(f.0, |s| {
                    m.by_prefix
                        .iter()
                        .find(|(p, _)| s.starts_with(p.as_str()))
                        .map(|x| x.1.clone())
                })
                .flatten()
        {
            return x;
        }
        m.default.clone()
    }

    pub(crate) fn path_steps(&self, p: PathId) -> Option<&[Step]> {
        self.paths.steps.get(p.0 as usize).map(|b| &**b)
    }

    pub(crate) fn path_extend(&self, p: PathId, s: Step) -> PathId {
        if let Some(&q) = self.paths.ext.read().get(&(p, s)) {
            return q;
        }
        let mut steps: Vec<Step> = self.path_steps(p).map(|x| x.to_vec()).unwrap_or_default();
        steps.push(s);
        let q = self.path(&steps);
        self.paths.ext.write().insert((p, s), q);
        q
    }

    pub(crate) fn projection(&self, p: ProjId) -> Option<&Projection> {
        self.projections.get(usize::from(p.0))
    }

    pub(crate) fn pend(&self, n: NodeId) {
        self.pending.lock().nodes.push(n);
    }

    pub(crate) fn log_outside(&self, n: NodeId, cause: Cause, field: Option<Field>) {
        let mut p = self.pending.lock();
        p.causes.push((n, cause));
        if let Some(f) = field {
            *p.refuted_by_field.entry(f).or_default() += 1;
        }
    }

    /// What a walk did: into the worker's counts, or the pending ones.
    pub(crate) fn note_stats(&self, w: Option<&Worker>, st: &CommitStats) {
        match w {
            Some(w) => w.note(st),
            None => {
                let mut p = self.pending.lock();
                p.stats.add(st);
            }
        }
    }

    /// The pending nodes, taken; their causes and counts go to the worker.
    pub(crate) fn take_pending(&self, w: &Worker) -> Vec<NodeId> {
        let mut p = self.pending.lock();
        let nodes = std::mem::take(&mut p.nodes);
        let causes = std::mem::take(&mut p.causes);
        let rbf = std::mem::take(&mut p.refuted_by_field);
        let st = std::mem::take(&mut p.stats);
        drop(p);
        w.note(&st);
        let mut log = w.log.lock();
        log.causes.extend(causes);
        for (f, k) in rbf {
            *log.refuted_by_field.entry(f).or_default() += k;
        }
        nodes
    }

    /// A marked node's run committed clean: its output, at the version
    /// the run began at (an edit taken while it ran may move what it read).
    pub(crate) fn note_settled(&self, node: &Node, output: ValueId, version: u64) {
        if self.marked_n.load(Ordering::Relaxed) == 0 || !self.marked.read().contains(&node.id) {
            return;
        }
        self.settled.lock().push(Settled {
            node: node.id,
            version,
            output,
        });
    }

    /// The marked nodes settled since the last take, at a quiet point:
    /// each once, with its output now and the version now, which nothing
    /// queued or running can move (a report made while it ran may name an
    /// output an edit taken since made stale).
    pub(crate) fn take_settled_quiet(&self) -> Vec<Settled> {
        let items = self.take_settled();
        let version = self.version.load(Ordering::Acquire);
        let mut seen = FxHashSet::default();
        let mut out: Vec<Settled> = items
            .iter()
            .rev()
            .filter(|s| seen.insert(s.node))
            .filter_map(|s| {
                self.output(s.node).map(|output| Settled {
                    node: s.node,
                    version,
                    output,
                })
            })
            .collect();
        out.reverse();
        out
    }

    pub fn register(&self, op: Arc<dyn Operation>) -> OpId {
        OpId(u32::try_from(self.ops.push(op)).expect("operation ids"))
    }

    /// The client's append, for its relations [`Rel::Append`]
    /// (`Ctx::define_append_with`); set once, before any is made.
    pub fn set_append(&self, f: AppendFn) {
        let _ = self.append.set(f);
    }

    /// Relation `c`'s value on `input`, the value reaching it.
    ///
    /// # Panics
    ///
    /// On an append relation with no append set ([`Engine::set_append`]).
    pub(crate) fn rel_apply(&self, c: Rel, input: Option<ValueId>) -> ValueId {
        let v = self.values();
        match c {
            Rel::Add(c) => v.int(input.and_then(|x| v.as_int(x)).unwrap_or(0).wrapping_add(c)),
            Rel::Append(items) => {
                (self.append.get().expect("an append relation needs the client's append"))(input, items, v)
            }
        }
    }

    /// [`Engine::register_projection`], with the projection's answer where
    /// the field has no value at all: `none`, an immediate value (a small
    /// int or a bool, never collected). Without it, no value projects to
    /// none, and a reader through the projection is asked again when a
    /// first definition comes whatever it projects to; with it, one whose
    /// projection is `none` leaves it standing (a token's step class:
    /// an undefined name's is a plain macro's, both stepped over alike).
    pub fn register_projection_with_none(&self, p: Projection, none: ValueId) -> ProjId {
        let id = self.register_projection(p);
        self.proj_none.write().insert(id, none);
        id
    }

    pub(crate) fn projection_of_none(&self, p: ProjId) -> Option<ValueId> {
        self.proj_none.read().get(&p).copied()
    }

    pub fn register_projection(&self, p: Projection) -> ProjId {
        let i = self.projections.push(p);
        // (the last is `read::SITE`)
        assert!(i < PROJ_PATHS - 1, "too many projections");
        ProjId(u16::try_from(i).expect("projection ids"))
    }

    /// A path interned; the same steps give the same id.
    pub fn path(&self, steps: &[Step]) -> PathId {
        if let Some(&p) = self.paths.by_steps.read().get(steps) {
            return p;
        }
        let mut by = self.paths.by_steps.write();
        if let Some(&p) = by.get(steps) {
            return p;
        }
        let boxed: Box<[Step]> = steps.into();
        let i = self.paths.steps.push(boxed.clone());
        let p = PathId(u32::try_from(i).expect("path ids"));
        by.insert(boxed, p);
        p
    }

    fn make_unit(&self, start: Pos, end: Pos) -> UnitId {
        let i = self.units.reserve();
        let id = UnitId(u32::try_from(i).expect("unit ids"));
        self.units.set(
            i,
            Unit {
                start,
                end,
                last: AtomicU64::new(start.0),
            },
        );
        let sid = SegId(u32::try_from(self.segs.reserve()).expect("segment ids"));
        self.segs
            .set(sid.0 as usize, Arc::new(Segment::new(sid, id, start, end)));
        self.order.insert(start, sid);
        id
    }

    /// A unit after the last one made.
    pub fn new_unit(&self) -> UnitId {
        let k = self.units.len() as u64;
        let start = Pos((k + 1) * UNIT_SPAN);
        self.make_unit(start, Pos(start.0 + UNIT_SPAN))
    }

    /// A unit in the gap after `node` (and its placements).
    pub fn new_unit_after(&self, node: NodeId) -> UnitId {
        let end = commit::subtree_end(self, node);
        let endn = self.node(end);
        loop {
            let Some((seg, mut inner)) = own_write(self, endn) else {
                return self.new_unit();
            };
            let p = endn.pos_hint();
            let next = inner
                .nodes
                .range((std::ops::Bound::Excluded(p), std::ops::Bound::Unbounded))
                .next()
                .map_or(inner.hi, |(q, _)| *q);
            if next.0 - p.0 < 8 {
                if !seg.has_room(&inner, 4) {
                    drop(inner);
                    self.order.rebalance(self, seg.id, 4);
                    continue;
                }
                seg.relabel(&mut inner, self);
                continue;
            }
            let quarter = (next.0 - p.0) / 4;
            let (a, b) = (Pos(p.0 + quarter), Pos(p.0 + 3 * quarter));
            let upper = SegId(u32::try_from(self.segs.reserve()).expect("segment ids"));
            seg.split_at(&mut inner, self, b, upper);
            inner.hi = a;
            drop(inner);
            let i = self.units.reserve();
            let id = UnitId(u32::try_from(i).expect("unit ids"));
            self.units.set(
                i,
                Unit {
                    start: a,
                    end: b,
                    last: AtomicU64::new(a.0),
                },
            );
            let sid = SegId(u32::try_from(self.segs.reserve()).expect("segment ids"));
            self.segs.set(sid.0 as usize, Arc::new(Segment::new(sid, id, a, b)));
            self.order.insert(a, sid);
            return id;
        }
    }

    /// A node at the end of `unit`, dirty.
    pub fn push(&self, unit: UnitId, op: OpId, args: Vec<ValueId>) -> NodeId {
        let id = self.next_id(None, op, &args);
        self.push_as(unit, op, args, id)
    }

    /// `push`, the node's id reserved before.
    fn push_as(&self, unit: UnitId, op: OpId, args: Vec<ValueId>, id: NodeId) -> NodeId {
        let (node, pred) = commit::built(self, unit, None, op, args, id);
        let node = self.push_node(node, pred);
        self.stats.nodes_made.fetch_add(1, Ordering::Relaxed);
        enqueue(
            self,
            None,
            &node,
            Wake {
                by: None,
                cause: Cause::Created { by: None },
                at_ns: self.now_ns(),
            },
        );
        let mut st = CommitStats::default();
        settle_predictions(self, None, &node, &mut st);
        self.note_stats(None, &st);
        id
    }

    /// A built node at the end of its unit, in its last segment.
    pub(crate) fn push_node(&self, node: Arc<Node>, pred: Predicted) -> Arc<Node> {
        let unit = node.unit;
        let u = self.unit(unit);
        loop {
            let seg = self.seg(self.order.seg_at(Pos(u.end.0 - 1)));
            let mut inner = seg.inner.write();
            if seg.unit != unit || Pos(u.end.0 - 1) >= inner.hi {
                continue;
            }
            if Segment::needs_split(&inner) {
                let sid = SegId(u32::try_from(self.segs.reserve()).expect("segment ids"));
                seg.split(&mut inner, self, sid);
                continue;
            }
            let p = match inner.nodes.keys().next_back().copied() {
                None => u.start,
                Some(l) => {
                    if l.0 + GAP < inner.hi.0 {
                        Pos(l.0 + GAP)
                    } else {
                        assert!(inner.hi.0 - l.0 >= 2, "unit {} is out of labels", unit.0);
                        Pos(l.0 + (inner.hi.0 - l.0) / 2)
                    }
                }
            };
            node.seg.store(seg.id.0, Ordering::Release);
            node.pos.store(p.0, Ordering::Release);
            self.nodes
                .set(usize::try_from(node.id.raw()).unwrap_or(usize::MAX), node.clone());
            inner.nodes.insert(p, node.id);
            self.structure_changed();
            inner.holes += 1;
            inner.by_op.entry(node.op()).or_default().push(node.id);
            commit::file_predicted(self, seg, &mut inner, &node, pred);
            u.last.store(p.0, Ordering::Release);
            return node;
        }
    }

    /// Nodes at the end of `unit`, in order, dirty, as `push` makes them:
    /// built (their predictions asked) and filed in segments of their own,
    /// half a segment's room each, on `threads` threads; the order's list
    /// takes those segments in one insert.
    pub fn push_many(&self, unit: UnitId, op: OpId, args: Vec<Vec<ValueId>>, threads: usize) -> Vec<NodeId> {
        self.push_named(unit, op, args, &[], threads)
    }

    /// `push_many`, the nodes' ids the next ones in the order `names` gives:
    /// node `k`'s is the `names[k]`-th (a permutation; empty: in order). An
    /// id is a node's name, never its place: a client that names a node by
    /// what it is, not by how many come before it, finds in one graph what
    /// it kept of another under the same name.
    ///
    /// # Panics
    /// If `names` is neither empty nor one for each node.
    pub fn push_named(
        &self,
        unit: UnitId,
        op: OpId,
        args: Vec<Vec<ValueId>>,
        names: &[usize],
        threads: usize,
    ) -> Vec<NodeId> {
        let n = args.len();
        assert!(names.is_empty() || names.len() == n, "a name for each node");
        // (an earlier build's ids given: each its own of those, by what it is,
        // `Engine::set_ids`, in the order pushed)
        let given = self.given_ids(None, args.iter().map(|a| (op, &a[..], true)));
        let first_id = if given.is_empty() { self.nodes.reserve_n(n) } else { 0 };
        let id_of = |k: usize| match given.get(k).copied().flatten() {
            Some(id) => id,
            None => NodeId::from_raw((first_id + names.get(k).copied().unwrap_or(k)) as u64),
        };
        let u = self.unit(unit);
        // the unit's last segment gives up its labels after its last node
        let (old, p0) = loop {
            let seg = self.seg(self.order.seg_at(Pos(u.end.0 - 1)));
            let inner = seg.inner.read();
            if seg.unit != unit || Pos(u.end.0 - 1) >= inner.hi {
                continue;
            }
            let last = inner.nodes.keys().next_back().copied().unwrap_or(seg.lo.max(u.start));
            break (seg.clone(), Pos(last.0 + GAP));
        };
        if n < PUSH_RUN || p0.0.saturating_add((n as u64 + 1) * GAP) >= u.end.0 {
            return (0..n)
                .zip(args)
                .map(|(k, a)| self.push_as(unit, op, a, id_of(k)))
                .collect();
        }
        let label = |k: usize| Pos(p0.0 + k as u64 * GAP);
        let runs = n.div_ceil(PUSH_RUN);
        let sids: Vec<SegId> = (0..runs)
            .map(|_| SegId(u32::try_from(self.segs.reserve()).expect("segment ids")))
            .collect();
        // (each thread its runs, every `t`-th, their arguments its own)
        let t = threads.clamp(1, runs);
        let mut shares: Vec<Vec<(usize, Vec<Vec<ValueId>>)>> = (0..t).map(|_| Vec::new()).collect();
        let mut args = args.into_iter();
        for r in 0..runs {
            shares[r % t].push((r, args.by_ref().take(PUSH_RUN).collect()));
        }
        let made = |r: usize, xs: Vec<Vec<ValueId>>| {
            let (a, b) = (r * PUSH_RUN, ((r + 1) * PUSH_RUN).min(n));
            let hi = if r + 1 == runs { u.end } else { label(b) };
            let seg = Arc::new(Segment::new(sids[r], unit, label(a), hi));
            {
                let mut inner = seg.inner.write();
                for (k, x) in (a..b).zip(xs) {
                    let id = id_of(k);
                    let (node, pred) = commit::built(self, unit, None, op, x, id);
                    let p = label(k);
                    node.seg.store(seg.id.0, Ordering::Release);
                    node.pos.store(p.0, Ordering::Release);
                    *node.woke.lock() = Some(Wake {
                        by: None,
                        cause: Cause::Created { by: None },
                        at_ns: self.now_ns(),
                    });
                    self.nodes.set(id.raw() as usize, node.clone());
                    inner.nodes.insert(p, id);
                    self.structure_changed();
                    inner.holes += 1;
                    inner.by_op.entry(op).or_default().push(id);
                    commit::file_predicted(self, &seg, &mut inner, &node, pred);
                }
            }
            self.segs.set(sids[r].0 as usize, seg);
        };
        crate::crew::scope(|s| {
            let mut shares = shares.into_iter();
            let mine = shares.next().expect("a share");
            for share in shares {
                s.spawn(|| share.into_iter().for_each(|(r, xs)| made(r, xs)));
            }
            mine.into_iter().for_each(|(r, xs)| made(r, xs));
        });
        self.order
            .insert_many((0..runs).map(|r| (label(r * PUSH_RUN), sids[r])).collect());
        old.inner.write().hi = p0;
        u.last.store(label(n - 1).0, Ordering::Release);
        self.stats.nodes_made.fetch_add(n as u64, Ordering::Relaxed);
        let ids: Vec<NodeId> = (0..n).map(id_of).collect();
        self.pending.lock().nodes.extend_from_slice(&ids);
        let mut st = CommitStats::default();
        for id in &ids {
            settle_predictions(self, None, self.node(*id), &mut st);
        }
        self.note_stats(None, &st);
        ids
    }

    /// The node that took `n`, if it is taken, else the nearest pushed
    /// sibling before `n` that is not inert, re-asked
    /// when its claim may have changed shape (`Cause::Structure`).
    fn wake_claimer(&self, n: &Node) {
        // (a node taken: the node that took it, a continuation placed
        // after a sibling as much as a sibling)
        if n.taken()
            && let Some(c) = n.claimer()
        {
            let c = self.node(c);
            if c.state() != State::Gone {
                mark_dirty(
                    self,
                    None,
                    c,
                    Wake {
                        by: Some(n.id),
                        cause: Cause::Structure,
                        at_ns: self.now_ns(),
                    },
                );
                return;
            }
        }
        let mut cur = Some(n.seg_hint());
        let mut upper = Some(n.pos_hint());
        while let Some(sid) = cur {
            let seg = self.seg(sid);
            if seg.unit != n.unit {
                return;
            }
            let found = {
                let inner = seg.inner.read();
                let hi = upper.map_or(std::ops::Bound::Unbounded, std::ops::Bound::Excluded);
                let mut found = None;
                for (_, id) in inner.nodes.range((std::ops::Bound::Unbounded, hi)).rev() {
                    let s = self.node(*id);
                    if s.parent.is_some() || s.state() == State::Gone || s.taken() || !self.op(s.op()).sibling() {
                        continue;
                    }
                    found = Some(s.clone());
                    break;
                }
                found
            };
            if let Some(c) = found {
                if c.run_record().is_some_and(|r| r.claim > 0) {
                    mark_dirty(
                        self,
                        None,
                        &c,
                        Wake {
                            by: Some(n.id),
                            cause: Cause::Structure,
                            at_ns: self.now_ns(),
                        },
                    );
                }
                return;
            }
            upper = None;
            cur = self.order.prev(sid, seg.lo);
        }
    }

    fn inserted(&self, node: &Arc<Node>, near: &Node) -> NodeId {
        self.stats.nodes_made.fetch_add(1, Ordering::Relaxed);
        self.stats.edits.fetch_add(1, Ordering::Relaxed);
        enqueue(
            self,
            None,
            node,
            Wake {
                by: None,
                cause: Cause::Created { by: None },
                at_ns: self.now_ns(),
            },
        );
        let mut st = CommitStats::default();
        settle_predictions(self, None, node, &mut st);
        self.note_stats(None, &st);
        self.wake_claimer(near);
        if near.taken() {
            self.wake_claimer(node);
        }
        node.id
    }

    /// A node after `node` (and its placements), dirty.
    pub fn insert_after(&self, node: NodeId, op: OpId, args: Vec<ValueId>) -> NodeId {
        let near = self.node(node);
        let id = self.next_id(None, op, &args);
        let (n, pred) = commit::built(self, near.unit, None, op, args, id);
        let n = place_after(self, node, n, pred);
        self.inserted(&n, near)
    }

    /// A node placed beside node `beside` as its placer placed it: after
    /// it (and its placements, and what others placed after it) or
    /// before it, with its placer, anchor and slot, listed among the
    /// placer's placements next to it, dirty. The placer's next run
    /// placing the same (op, args) there keeps it (`match_placements`):
    /// a client that edits a run's placements in step with texts of its
    /// own makes no second node. Beside a node no run placed:
    /// `insert_after`, `insert_before`.
    pub fn insert_placed(&self, beside: NodeId, after: bool, op: OpId, args: Vec<ValueId>) -> NodeId {
        let near = self.node(beside);
        let Some(placer) = near
            .parent
            .filter(|&p| self.node(p).run_record().is_some_and(|r| r.placed.contains(&beside)))
        else {
            return if after {
                self.insert_after(beside, op, args)
            } else {
                self.insert_before(beside, op, args)
            };
        };
        let id = self.next_id(Some(placer), op, &args);
        let (n, pred) = commit::built(self, near.unit, Some(placer), op, args.clone(), id);
        n.follows.store(near.follows.load(Ordering::Acquire), Ordering::Release);
        n.anchor.store(near.anchor.load(Ordering::Acquire), Ordering::Release);
        n.slot.store(near.slot(), Ordering::Release);
        let Some(n) = commit::place_beside(self, beside, after, n, pred) else {
            return self.insert_after(placer, op, args);
        };
        commit::edit_placed(self, placer, |v| {
            let i = v
                .iter()
                .position(|&x| x == beside)
                .map_or(v.len(), |i| i + usize::from(after));
            v.insert(i, id);
        });
        self.inserted(&n, near)
    }

    /// Removes a placed node and its placements (`remove`), and takes it
    /// out of its placer's placements: the inverse of `insert_placed`.
    pub fn remove_placed(&self, node: NodeId) {
        if let Some(p) = self.node(node).parent {
            commit::edit_placed(self, p, |v| v.retain(|&x| x != node));
        }
        self.remove(node);
    }

    /// A node before `node`, dirty.
    pub fn insert_before(&self, node: NodeId, op: OpId, args: Vec<ValueId>) -> NodeId {
        let near = self.node(node);
        let id = self.next_id(None, op, &args);
        let (n, pred) = commit::built(self, near.unit, None, op, args, id);
        let mut tries = 0;
        loop {
            let Some((seg, mut inner)) = own_write(self, near) else {
                let n = self.push_node(n, pred);
                return self.inserted(&n, near);
            };
            if Segment::needs_split(&inner) {
                let sid = SegId(u32::try_from(self.segs.reserve()).expect("segment ids"));
                seg.split(&mut inner, self, sid);
                continue;
            }
            if !seg.has_room(&inner, 1) && (tries < ROOM_TRIES || !seg.can_place(&inner)) {
                drop(inner);
                tries += 1;
                assert!(tries <= 2 * ROOM_TRIES, "no room after rebalances");
                self.order.rebalance(self, seg.id, 1);
                continue;
            }
            let p = match seg.gap_before(&inner, near.pos_hint()) {
                Some(p) => p,
                None => {
                    seg.relabel(&mut inner, self);
                    seg.gap_before(&inner, near.pos_hint()).expect("a gap after a relabel")
                }
            };
            n.seg.store(seg.id.0, Ordering::Release);
            n.pos.store(p.0, Ordering::Release);
            self.nodes
                .set(usize::try_from(id.raw()).unwrap_or(usize::MAX), n.clone());
            inner.nodes.insert(p, id);
            self.structure_changed();
            inner.holes += 1;
            inner.by_op.entry(op).or_default().push(id);
            commit::file_predicted(self, seg, &mut inner, &n, pred);
            drop(inner);
            return self.inserted(&n, near);
        }
    }

    /// The node's text changed: same id, same position, new (op, args),
    /// dirty; what its old run defined is re-asked at its next commit.
    pub fn replace(&self, node: NodeId, op: OpId, args: Vec<ValueId>) {
        let n = self.node(node);
        let old_op = n.op();
        if old_op != op
            && let Some((_, mut inner)) = own_write(self, n)
        {
            if let Some(v) = inner.by_op.get_mut(&old_op) {
                v.retain(|&x| x != node);
            }
            inner.by_op.entry(op).or_default().push(node);
            n.op.store(op.0, Ordering::Release);
        }
        let mut effect = self.op(op).effect(&args, &self.values);
        if matches!(effect, crate::api::Effect::Scope(_))
            && old_op == op
            && n.record().is_some()
            && self.op(op).same_effect(&n.args(), &args, &self.values)
        {
            effect = crate::api::Effect::Pending;
        }
        *n.text.write() = args.into();
        self.structure_changed();
        // (its text is what a read of its siblings answers)
        commit::check_pullers(self, None, n, None);
        self.stats.edits.fetch_add(1, Ordering::Relaxed);
        n.effect.store(crate::node::pack_effect(effect), Ordering::Release);
        if n.taken() {
            self.wake_claimer(n);
            return;
        }
        // (its operation's brackets now: readers after it see them before
        // it runs)
        let mut st = CommitStats::default();
        commit::file_effect(self, None, n, None, &mut st);
        self.note_stats(None, &st);
        // (what it defines now is not known: the readers it reached, and
        // the nodes after it never run, wait for it, `sched::hold_for`)
        crate::sched::mark_edited(self, n);
        mark_dirty(
            self,
            None,
            n,
            Wake {
                by: None,
                cause: Cause::Edited,
                at_ns: self.now_ns(),
            },
        );
    }

    /// Removes a node and its placements (`commit::unfile`).
    pub fn remove(&self, node: NodeId) {
        let n = self.node(node);
        let was_inert = n.taken();
        self.stats.edits.fetch_add(1, Ordering::Relaxed);
        let (at, unit) = (n.pos_hint(), n.unit);
        unfile(self, None, n);
        // (the first node after it to run again runs first on what it
        // left: those after it wait for that one, `sched::mark_front`)
        if self.epoch.load(Ordering::Acquire) > 0 {
            crate::sched::mark_front(self, at, unit);
        }
        if was_inert {
            self.wake_claimer(n);
        }
    }

    /// Marks every node whose (op, args) passes `pred` dirty.
    pub fn refresh_where(&self, pred: &dyn Fn(OpId, &[ValueId], &Values) -> bool) {
        for i in 0..self.nodes.len() {
            let Some(n) = self.nodes.get(i) else {
                continue;
            };
            if matches!(n.state(), State::Gone | State::Inert | State::RunningInert) {
                continue;
            }
            if pred(n.op(), &n.args(), &self.values) {
                crate::sched::mark_edited(self, n);
                mark_dirty(
                    self,
                    None,
                    n,
                    Wake {
                        by: None,
                        cause: Cause::Edited,
                        at_ns: self.now_ns(),
                    },
                );
            }
        }
    }

    /// Asks every live node to run again from nothing in the next
    /// evaluation, its last record standing as its prediction: a clean
    /// build of the same text with every prediction right, definitions,
    /// contributions, placements, claims and the page layer alike
    /// (docs/spec-settled-checks.md §1; a measure and the tests' perfect
    /// predictor). Nothing about a run is kept but what others read of it:
    /// a first run neither stands on its record nor goes on from its state.
    pub fn rerun_all(&self) -> usize {
        let mut k = 0;
        let fold = std::env::var_os("PHITEX_ANEW_LOOP").is_some();
        for i in 0..self.nodes.len() {
            let Some(n) = self.nodes.get(i) else { continue };
            if n.state() != State::Clean {
                continue;
            }
            // (the layer's fold is its prediction whole: folded from
            // nothing beside the text, it takes back the nodes it had
            // placed and places others, `PHITEX_ANEW_LOOP=1`)
            if !fold && self.op(n.op()).works_at_frontier() {
                continue;
            }
            k += usize::from(mark_dirty(
                self,
                None,
                n,
                Wake {
                    by: None,
                    cause: Cause::Created { by: None },
                    at_ns: self.now_ns(),
                },
            ));
        }
        // (`PHITEX_ANEW_STARTS=1`: each text node on the state it started
        // from, checked once, `crate::start`)
        if std::env::var_os("PHITEX_ANEW_STARTS").is_some() {
            for i in 0..self.nodes.len() {
                if let Some(n) = self.nodes.get(i).filter(|n| n.state() == State::Dirty) {
                    *n.start.lock() = self.start_of(n, &mut Reach::default()).map(Arc::new);
                }
            }
            self.front.on.store(true, Ordering::Release);
        }
        self.anew.store(true, Ordering::Release);
        self.anew_free.store(
            !fold && std::env::var_os("PHITEX_ANEW_HOLD").is_none(),
            Ordering::Release,
        );
        k
    }

    /// The state `n` started from, as its last run read it: each field it
    /// read where what reaches it is read, with the value there now. None
    /// for the layer's fold and a node run only at quiet points, whose runs
    /// are given none.
    pub(crate) fn start_of(&self, n: &Node, reach: &mut Reach) -> Option<crate::start::Start> {
        let op = self.op(n.op());
        // (`PHITEX_STARTS_TEXT=1`, a measure: nor for a finisher)
        if op.works_at_frontier()
            || op.final_only()
            || (op.settles_at_quiet() && std::env::var_os("PHITEX_STARTS_TEXT").is_some())
        {
            return None;
        }
        let r = n.run_record()?;
        let mut m: FxHashMap<Field, crate::start::Defined> = FxHashMap::default();
        let mut there = Vec::new();
        // (and what its first run read, where kept: a first run elsewhere
        // may go as the first did here)
        let first = self.front.first.lock().get(&n.id).cloned();
        let mut read = Vec::new();
        for rd in r.reads.iter().chain(first.iter().flat_map(|r| r.reads.iter())) {
            let crate::node::ReadKind::Field { f, at } = *rd.kind() else {
                continue;
            };
            read.push((f, at));
            // (the fields a names read finds: filed on the list alone)
            let list = read::names_list(self, rd.path()).filter(|&l| l == f);
            if let (Some(_), crate::node::Anchor::Me | crate::node::Anchor::Before(_)) = (list, at) {
                let p = if let crate::node::Anchor::Before(p) = at {
                    p
                } else {
                    n.id
                };
                let gs = read::found_fields(self, n.id, f, rd.path(), p, false);
                read.extend(gs.into_iter().map(|g| (g, at)));
            }
        }
        for (f, at) in read {
            // (at another node, what reaches there and from which)
            let (p, own) = match at {
                crate::node::Anchor::Me => (n.id, false),
                crate::node::Anchor::Before(p) => (p, false),
                crate::node::Anchor::AfterOwn(p) => (p, true),
                crate::node::Anchor::End(_) | crate::node::Anchor::Final => continue,
            };
            if at != crate::node::Anchor::Me
                && let Some(x) = read::reaching_at(self, f, p, own)
            {
                there.push((f, p, own, (x.value, x.by)));
            }
            if own || (at != crate::node::Anchor::Me && n.parent != Some(p)) {
                continue;
            }
            let at = p;
            if f == self.depth_field || m.contains_key(&f) {
                continue;
            }
            if at == n.id {
                if let Some(x) = reach.at(self, f, n) {
                    m.insert(f, x);
                }
            } else if let Some(x) = read::reaching_at(self, f, at, false) {
                m.insert(f, (x.value, x.by));
            }
        }
        Some(crate::start::Start::defined(m).with_at(there))
    }

    /// Keeps from here the record of each node's first run where it runs again
    /// (`on`; else none, and those kept are dropped), for
    /// [`Engine::starts_out`]: a file loaded by commands on a node's first
    /// run is loaded from its record on the next, whose reads are fewer, and
    /// a first run given a start of those stood at the first name it lacked
    /// until the preamble was done (Grail's picture 534, 0.7 s, after it).
    pub fn keep_first_runs(&self, on: bool) {
        self.front.first.lock().clear();
        self.front.keep_first.store(on, Ordering::Release);
    }

    /// The start state of each live node its last run read
    /// ([`Engine::start_of`]), by the node's id ([`Engine::ids_out`]).
    pub fn starts_out(&self) -> Vec<(u64, crate::start::Start)> {
        let mut out = Vec::new();
        let mut reach = Reach::default();
        for sid in self.order.all() {
            let ids: Vec<NodeId> = self.seg(sid).inner.read().nodes.values().copied().collect();
            for n in ids.into_iter().filter_map(|n| self.placed_node(n)) {
                let s = match n.state() {
                    State::Clean => self.start_of(n, &mut reach),
                    State::Inert => Some(crate::start::Start::claimed()),
                    _ => None,
                };
                out.extend(s.map(|s| (n.id.raw(), s)));
                reach.past(n);
            }
        }
        out
    }

    /// Gives the text's nodes the states they start from
    /// ([`crate::Start`], docs/spec-settled-checks.md): `p` is asked at each
    /// node's first run of the next evaluation, and dropped at its end.
    pub fn set_starts(&self, p: Arc<dyn crate::start::Starts>) {
        *self.front.given.write() = Some(p);
        self.front.on.store(true, Ordering::Release);
    }

    /// `f`, which makes values on a thread that is no worker's while an
    /// evaluation goes on, with no collection made meanwhile: a collection's
    /// barrier waits for the workers alone. What `f` makes is where a collection
    /// finds it (`Operation::roots`, `Starts::roots`) as it ends. Not one within
    /// another: a collection that waits between the two is waited for by both.
    /// (A string made as a collection made the store's index anew was in none,
    /// and was made again, with another id, by who asked for it next: `amsldoc`
    /// on starts, its first page's keys defined under the one name and looked for
    /// under the other, the page dropped as nobody's, and no PDF written after.)
    pub fn beside<R>(&self, f: impl FnOnce() -> R) -> R {
        let _none_collects = self.beside.read().unwrap_or_else(std::sync::PoisonError::into_inner);
        f()
    }

    /// Whether starts are given and the evaluation they are for is not over.
    pub fn starts_on(&self) -> bool {
        self.front.on.load(Ordering::Acquire)
    }

    /// The value each field read back (`At::Final`) begins the next
    /// evaluation with, in place of none: what an earlier build's last pass
    /// left ([`Engine::finals_out`]). With [`Engine::set_starts`] alone.
    pub fn set_finals(&self, fs: impl IntoIterator<Item = (Field, Option<ValueId>)>) {
        *self.front.finals.write() = fs.into_iter().collect();
    }

    /// The ids of an earlier build's nodes ([`Engine::ids_out`]), and how many
    /// ids it gave: a node pushed, inserted or placed from here to the next
    /// evaluation's end that stands for one of them ([`crate::names`]) takes
    /// its id, any other one past them all. An id is part of what nodes are
    /// placed with and of the names of fields: given in the order of the
    /// pushes alone, one paragraph more gave every node after it another, and
    /// nothing kept of them was found. With [`Engine::set_starts`].
    pub fn set_ids(&self, ids: &[NamedId], n: u64) {
        *self.front.ids.write() = Some(Arc::new(crate::names::Ids::new(ids)));
        self.front.had.store(n, Ordering::Release);
        *self.front.ranks.write() = (ids.iter().filter(|x| x.0 == 0).enumerate())
            .map(|(i, x)| (NodeId::from_raw(x.2), i))
            .collect();
        let taken = self.nodes.len();
        let all = usize::try_from(n).unwrap_or(0);
        if all > taken {
            self.nodes.reserve_n(all - taken);
        }
    }

    /// Each node's id by its placer and name, those pushed in the line's
    /// order, a placer's in the order it placed them; and how many ids this
    /// build gave.
    pub fn ids_out(&self) -> (Vec<NamedId>, u64) {
        let name = |n: &Node| self.node_name(n.op(), &n.args());
        let live = |id: NodeId| self.placed_node(id).filter(|n| n.state() != State::Gone);
        let mut ids = Vec::new();
        for sid in self.order.all() {
            let at: Vec<NodeId> = self.seg(sid).inner.read().nodes.values().copied().collect();
            ids.extend(
                at.into_iter()
                    .filter_map(live)
                    .filter(|n| n.parent.is_none())
                    .map(|n| (0, name(n), n.id.raw())),
            );
        }
        for p in (0..self.nodes.len()).filter_map(|i| self.nodes.get(i)) {
            if p.state() == State::Gone {
                continue;
            }
            let Some(r) = p.record() else { continue };
            ids.extend(
                r.placed
                    .iter()
                    .filter_map(|&c| live(c))
                    .map(|c| (p.id.raw() + 1, name(c), c.id.raw())),
            );
        }
        (ids, self.nodes.len() as u64)
    }

    /// An id for a node about to be made with `op` on `args`, by `placer` if
    /// a run places it: the one an earlier build gave the node it stands for
    /// ([`Engine::set_ids`]), else the next.
    pub(crate) fn next_id(&self, placer: Option<NodeId>, op: OpId, args: &[ValueId]) -> NodeId {
        let ids = self.front.ids.read().clone();
        ids.and_then(|x| x.take_one(placer.map_or(0, |p| p.raw() + 1), self.node_name(op, args)))
            .and_then(|id| self.free_id(id))
            .unwrap_or_else(|| NodeId::from_raw(self.nodes.reserve() as u64))
    }

    /// [`Engine::next_id`] of nodes placed together, in their order, for each
    /// to be made (the flag); none where no ids are given.
    pub(crate) fn given_ids<'a>(
        &self,
        placer: Option<NodeId>,
        what: impl Iterator<Item = (OpId, &'a [ValueId], bool)>,
    ) -> Vec<Option<NodeId>> {
        let Some(ids) = self.front.ids.read().clone() else {
            return Vec::new();
        };
        let (names, new): (Vec<u64>, Vec<bool>) = what.map(|(op, a, new)| (self.node_name(op, a), new)).unzip();
        ids.take(placer.map_or(0, |p| p.raw() + 1), &names, &new)
            .into_iter()
            .zip(new)
            .map(|(id, new)| {
                new.then(|| {
                    id.and_then(|id| self.free_id(id))
                        .unwrap_or_else(|| NodeId::from_raw(self.nodes.reserve() as u64))
                })
            })
            .collect()
    }

    /// `id` where no node of this build has it.
    fn free_id(&self, id: u64) -> Option<NodeId> {
        usize::try_from(id)
            .is_ok_and(|i| self.nodes.get(i).is_none())
            .then(|| NodeId::from_raw(id))
    }

    /// What tells a node from others in every build of a like text: its
    /// operation's name and what that says of its arguments
    /// ([`Operation::name_words`]).
    pub(crate) fn node_name(&self, op: OpId, args: &[ValueId]) -> u64 {
        match self.op(op).name_words(args, &self.values) {
            None => self.seed_key(op, args),
            Some(ws) => {
                let name = crate::values::hash_bytes(0x6e61_6d65, self.op(op).name().as_bytes());
                crate::values::hash_words(name, &ws)
            }
        }
    }

    /// The value published last of each field read back.
    pub fn finals_out(&self) -> Vec<(Field, Option<ValueId>)> {
        self.ranges
            .finals_state()
            .into_iter()
            .filter_map(|(f, r, _, _)| Some((f, r?.value)))
            .collect()
    }

    /// The runs made on a start, those the line confirmed and those it did
    /// not, since the last look.
    pub fn starts_checked(&self) -> (u64, u64, u64) {
        let f = &self.front;
        (
            f.used.swap(0, Ordering::Relaxed),
            f.stood.swap(0, Ordering::Relaxed),
            f.refuted.swap(0, Ordering::Relaxed),
        )
    }

    /// The nodes `n`'s last run placed, in order (tests).
    pub fn placed_by(&self, n: NodeId) -> Vec<NodeId> {
        self.node(n).record().map(|r| r.placed.clone()).unwrap_or_default()
    }

    /// Whether `a` stands before `b` on the line.
    pub fn before(&self, a: NodeId, b: NodeId) -> bool {
        self.node(a).pos_hint() < self.node(b).pos_hint()
    }

    pub fn output(&self, n: NodeId) -> Option<ValueId> {
        let node = self.nodes.get(usize::try_from(n.raw()).ok()?)?;
        if matches!(node.state(), State::Gone | State::Inert | State::RunningInert) {
            return None;
        }
        node.run_record().map(|r| r.output)
    }

    /// Its placements in order.
    pub fn children(&self, n: NodeId) -> Vec<NodeId> {
        self.node(n)
            .run_record()
            .map(|r| {
                r.placed
                    .iter()
                    .copied()
                    .filter(|&c| self.placed_node(c).is_some_and(|n| n.state() != State::Gone))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn claimed(&self, n: NodeId) -> Vec<NodeId> {
        let node = self.node(n);
        let k = node.run_record().map_or(0, |r| r.claim);
        let mut at = None;
        (0..k)
            .filter_map(|i| read::following_on(self, node, i, &mut at).map(|s| s.id))
            .collect()
    }

    /// The node whose definition of `f` reaches `n` (None: the environment).
    pub fn reaching_def(&self, n: NodeId, f: Field) -> Option<NodeId> {
        reaching_at(self, f, n, false)?.by
    }

    /// The value of `f` reaching `n` (None: none, the environment's),
    /// its alias definitions followed as a read before each alias's node
    /// gives them; nothing recorded (a client's question after an
    /// evaluation: the value a symbol of `f` as of `n` stands for).
    pub fn value_reaching(&self, n: NodeId, f: Field) -> Option<ValueId> {
        read::through_aliases(self, reaching_at(self, f, n, false)?.value)
    }

    /// `n`'s own definition of `f`.
    pub fn def_value(&self, n: NodeId, f: Field) -> Option<ValueId> {
        let node = self.node(n);
        loop {
            if node.state() == State::Gone {
                return None;
            }
            let seg = self.seg(node.seg_hint());
            let inner = seg.inner.read();
            let p = node.pos_hint();
            if inner.nodes.get(&p) != Some(&n) {
                continue;
            }
            return inner
                .defs
                .get(&f)
                .and_then(|m| m.get(&p))
                .filter(|d| d.by == n)
                .map(|d| d.plain(&self.values).value);
        }
    }

    /// `n`'s own definitions of `f`, one per depth.
    fn def_parts(&self, n: NodeId, f: Field) -> Vec<ValueId> {
        let node = self.node(n);
        loop {
            if node.state() == State::Gone {
                return Vec::new();
            }
            let seg = self.seg(node.seg_hint());
            let inner = seg.inner.read();
            let p = node.pos_hint();
            if inner.nodes.get(&p) != Some(&n) {
                continue;
            }
            return inner
                .defs
                .get(&f)
                .and_then(|m| m.get(&p))
                .filter(|d| d.by == n)
                .map(|d| d.parts(&self.values).iter().map(|x| x.value).collect())
                .unwrap_or_default();
        }
    }

    pub fn defs_of(&self, n: NodeId) -> Vec<(Field, ValueId)> {
        let node = self.node(n);
        let Some(r) = node.run_record() else {
            return Vec::new();
        };
        r.defs
            .iter()
            .map(|d| {
                (
                    d.f,
                    if d.rel.is_some() {
                        self.def_value(n, d.f).unwrap_or(d.value)
                    } else {
                        d.value
                    },
                )
            })
            .collect()
    }

    /// What `n`'s last run contributed, by field.
    pub fn contribs_of(&self, n: NodeId) -> Vec<(Field, ValueId)> {
        self.node(n)
            .run_record()
            .map(|r| r.contribs.clone())
            .unwrap_or_default()
    }

    /// The fold over all of `unit`'s contributions to `f`.
    pub fn acc_value(&self, unit: UnitId, f: Field) -> Option<ValueId> {
        if !self.contribs.has(f) {
            return None;
        }
        let u = self.unit(unit);
        Some(read::fold(self, f, Some(Pos(u.start.0 - 1)), Some(u.end)))
    }

    fn epoch_bucket(f: Field) -> usize {
        usize::try_from(crate::values::hash_words(0, &[f.0.raw()]) % EPOCH_BUCKETS as u64).unwrap_or(0)
    }

    /// `f`'s bucket's change count: loaded before a read, compared at the
    /// reader's commit.
    pub(crate) fn field_epoch(&self, f: Field) -> u64 {
        self.field_epochs[Self::epoch_bucket(f)].load(Ordering::SeqCst)
    }

    /// Counts a change of `f`'s definitions, contributions or environment
    /// value, made before this call.
    pub(crate) fn bump(&self, f: Field) {
        self.field_epochs[Self::epoch_bucket(f)].fetch_add(1, Ordering::SeqCst);
    }

    /// The predictions commits replaced ([`Engine::pred_pending`]),
    /// judged now the evaluation is quiet: confirmed where the node's
    /// last commit defines the field at its place with the predicted
    /// value and depth (a global definition of a node outside every
    /// scope standing for depth 0, as a commit confirms one), else
    /// refuted, by field. A node gone is neither.
    fn judge_predictions(&self, rep: &mut Report, by_field: &mut FxHashMap<Field, u64>) {
        let pending = std::mem::take(&mut *self.pred_pending.lock());
        for (n, f, value, depth) in pending {
            let Some(node) = self.placed_node(n).filter(|x| x.state() != State::Gone) else {
                continue;
            };
            let seg = self.seg(node.seg_hint());
            let inner = seg.inner.read();
            let now = inner
                .defs
                .get(&f)
                .and_then(|m| m.get(&node.pos_hint()))
                .map(|d| (d.value, d.depth));
            drop(inner);
            let at_top = || crate::read::depth_of(self, n) == Some(0);
            let right = now.is_some_and(|(x, d)| {
                x == value && (d == depth || (depth == 0 && d == crate::segment::GLOBAL && at_top()))
            });
            if right {
                rep.predictions_confirmed += 1;
            } else {
                rep.predictions_refuted += 1;
                *by_field.entry(f).or_default() += 1;
                crate::obs::pred_miss(f, now.is_some_and(|(x, _)| x == value));
            }
        }
    }

    /// The fold of contributions to `f` (default: `SeqMonoid`).
    pub fn declare_accumulator(&self, f: Field, m: Arc<dyn Monoid>) {
        self.monoids.write().by_field.insert(f, m);
    }

    pub fn declare_accumulator_prefix(&self, prefix: &str, m: Arc<dyn Monoid>) {
        self.monoids.write().by_prefix.push((prefix.to_owned(), m));
    }

    pub fn set_limits(&self, l: Limits) {
        // (counted where it collects, and where a memory limit is
        // measured against it: `Limits::memory_bytes`)
        self.values
            .count_payload(l.collect_at_bytes.is_some() || l.memory_bytes.is_some());
        *self.limits.write() = l;
    }

    pub fn limits(&self) -> Limits {
        *self.limits.read()
    }

    /// The version edits are reported at (`Settled::version`).
    pub fn set_version(&self, v: u64) {
        self.version.store(v, Ordering::Release);
    }

    pub fn set_environment(&self, env: impl IntoIterator<Item = (Field, ValueId)>) {
        let mut vals = self.env.values.write();
        let mut provided = self.env.provided.write();
        for (f, x) in env {
            vals.insert(f, Some(x));
            provided.remove(&f);
            self.bump(f);
        }
        self.env.changes.fetch_add(1, Ordering::AcqRel);
    }

    /// Changes environment values; readers of each changed field whose
    /// read reaches the environment are re-asked.
    pub fn update_environment(&self, changes: &[(Field, Option<ValueId>)]) {
        self.change_environment(changes, false);
    }

    /// [`Engine::update_environment`]; `provided`: the new values are the
    /// provider's answers, asked again ([`Engine::reask_provided`]), and
    /// stay the provider's.
    fn change_environment(&self, changes: &[(Field, Option<ValueId>)], provided: bool) {
        {
            let mut vals = self.env.values.write();
            let mut prov = self.env.provided.write();
            for (f, x) in changes {
                vals.insert(*f, *x);
                if !provided {
                    prov.remove(f);
                }
                self.bump(*f);
            }
            self.env.changes.fetch_add(1, Ordering::AcqRel);
        }
        let mut st = CommitStats::default();
        for (f, _) in changes {
            // (a loop-back value published from the environment)
            self.ranges.mark_dirty(*f);
            let readers = self.ranges.take_envs(*f);
            // (one whose answer stands is kept for the next change)
            let mut stands = Vec::new();
            for r in readers {
                if !crate::segment::live(self, r.node, r.serial) {
                    continue;
                }
                if apply_path(self, read::env_value(self, *f), r.path) == r.seen {
                    stands.push(r);
                } else {
                    mark_dirty(
                        self,
                        None,
                        self.node(r.node),
                        Wake {
                            by: None,
                            cause: Cause::Environment { field: *f },
                            at_ns: self.now_ns(),
                        },
                    );
                }
            }
            if !stands.is_empty() {
                self.ranges.add_envs(*f, std::mem::take(&mut stands), |r| {
                    crate::segment::live(self, r.node, r.serial)
                });
            }
            if let Some(first) = self.order.first() {
                commit::reask_from(self, None, *f, Pos(0), first, None, None, 0, &mut st);
            }
        }
        self.note_stats(None, &st);
    }

    pub fn environment(&self) -> Vec<(Field, ValueId)> {
        self.env
            .values
            .read()
            .iter()
            .filter_map(|(f, x)| x.map(|x| (*f, x)))
            .collect()
    }

    /// The provider's answers asked of it again (docs/spec-persisted-graph.md
    /// §3.3, a loaded graph's environment): each field whose value the
    /// provider gave ([`Env::provided`]), but those `skip` names (the
    /// client keys them its own way), is asked of the provider anew. One
    /// whose answer differs from the one held takes the new answer, and its
    /// readers are re-asked as by [`Engine::update_environment`], the edit
    /// path. The fields asked, and those that moved with their new answers.
    pub fn reask_provided(&self, skip: &dyn Fn(Field) -> bool) -> (usize, Vec<(Field, Option<ValueId>)>) {
        let mut asked: Vec<Field> = self.env.provided.read().iter().copied().filter(|&f| !skip(f)).collect();
        asked.sort_unstable_by_key(|f| f.0.raw());
        let moved: Vec<(Field, Option<ValueId>)> = {
            let p = self.env.provider.read();
            asked
                .iter()
                .filter_map(|&f| {
                    // (no provider: nothing answers it now, as a build
                    // without one would find)
                    let now = p.as_ref().and_then(|p| p(self.values(), f)).flatten();
                    let held = self.env.values.read().get(&f).copied().flatten();
                    (now != held).then_some((f, now))
                })
                .collect()
        };
        if !moved.is_empty() {
            self.change_environment(&moved, true);
        }
        (asked.len(), moved)
    }

    /// Those of `fields` whose value the provider gave asked of it again,
    /// as [`Engine::reask_provided`] asks them all: one that moved takes
    /// the new answer, its readers re-asked. How many moved.
    pub fn reask_answers(&self, fields: &[Field]) -> usize {
        let held: Vec<Field> = {
            let prov = self.env.provided.read();
            fields.iter().copied().filter(|f| prov.contains(f)).collect()
        };
        let moved: Vec<(Field, Option<ValueId>)> = held
            .into_iter()
            .filter_map(|f| {
                let now = self.ask_provider(f);
                let was = self.env.values.read().get(&f).copied().flatten();
                (now != was).then_some((f, now))
            })
            .collect();
        if !moved.is_empty() {
            self.change_environment(&moved, true);
        }
        moved.len()
    }

    /// What the provider answers for field `f` now, asked of it, not of
    /// the environment held (none: no answer, or no provider).
    pub fn ask_provider(&self, f: Field) -> Option<ValueId> {
        self.env
            .provider
            .read()
            .as_ref()
            .and_then(|p| p(self.values(), f))
            .flatten()
    }

    /// Answers environment misses.
    pub fn set_env_provider(&self, provider: Box<EnvProvider>) {
        *self.env.provider.write() = Some(provider);
    }

    pub fn clear_env_provider(&self) {
        *self.env.provider.write() = None;
    }

    /// A node's key across builds (docs/spec-seeded-reads.md): its
    /// operation's name and its arguments' content digests
    /// ([`Values::digest`], the same in every store).
    pub fn seed_key(&self, op: OpId, args: &[ValueId]) -> u64 {
        let name = self.op(op).name();
        let mut ws: Vec<u64> = Vec::with_capacity(args.len() + 1);
        ws.push(crate::values::hash_bytes(0x7365_6564, name.as_bytes()));
        ws.extend(args.iter().map(|&x| self.values.digest(x)));
        crate::values::hash_words(0x0073_6565_646b_6579, &ws)
    }

    /// The seeds of an earlier build, asked by key for each node made
    /// from now on (none: no more). A client gives them before the first
    /// evaluation of a document it has no graph of, and takes them back
    /// after it: from then on every node's last run is its own.
    pub fn set_seeds(&self, p: Option<Box<SeedProvider>>) {
        let on = p.is_some();
        *self.seeds.write() = p.map(Arc::from);
        self.seeds_on.store(on, Ordering::Release);
    }

    /// The fields whose names begin with one of `prefixes` are carried by
    /// no seed (docs/spec-seeded-reads.md): what a node defines there is
    /// not of its reads alone but of where the run went (a text piece's
    /// cut and its use by the page layer, which the page layer's runs
    /// settle), so its first run makes another value than its last run's,
    /// and a seed of it would be wrong for a run that is right.
    pub fn set_unseeded(&self, prefixes: Vec<String>) {
        *self.unseeded.write() = prefixes;
    }

    /// Whether a seed carries field `f`'s definition `x`: not an alias
    /// (it names a node of this process), not a field read back
    /// (`At::Final`, the loop's, which starts from the files the last
    /// build left), not one the client keeps out ([`Engine::set_unseeded`]).
    pub(crate) fn seed_carries(&self, f: Field, x: ValueId) -> bool {
        read::alias_of(&self.values, x).is_none()
            && self.ranges.published(f).is_none()
            && self
                .values
                .with_str(f.0, |s| !self.unseeded.read().iter().any(|p| s.starts_with(p.as_str())))
                .unwrap_or(true)
    }

    /// The seed of a node of `op` on `args`, where seeds are given.
    pub(crate) fn seed_of(&self, op: OpId, args: &[ValueId]) -> Option<Seed> {
        if !self.seeds_on.load(Ordering::Acquire) {
            return None;
        }
        let p = self.seeds.read().clone()?;
        p(&self.values, self.seed_key(op, args))
    }

    /// The seeds this build leaves for a later one (docs/spec-seeded-reads.md):
    /// per key ([`Engine::seed_key`]), each live node's last committed
    /// run's output, and a text node's definitions (the last of each
    /// field, with its locality; no alias, which names a node of this
    /// process; none of a field read back, `At::Final`, the loop's,
    /// which starts from the files the last build left) and brackets.
    /// Not of an operation that settles at quiet points (it has its own
    /// predictions, and its readers wait for its run). A key two nodes
    /// share with differing seeds is left out.
    pub fn seeds_out(&self) -> Vec<(u64, Seed)> {
        let mut by: FxHashMap<u64, Option<Seed>> = FxHashMap::default();
        for i in 0..self.nodes.len() {
            let Some(n) = self.nodes.get(i) else { continue };
            if n.state() != State::Clean || self.op(n.op()).settles_at_quiet() {
                continue;
            }
            // (a seed is a record made from the node's text now, of a run
            // that told the client nothing: one of other text is not the
            // run of this text, and one taken in place of a run that
            // told the client would tell it nothing, `RunRecord::made_from`,
            // `Ctx::told_outside`)
            let now = (n.op(), n.args());
            let Some(r) = n.run_record().filter(|r| !r.told && r.made_from(&now)) else {
                continue;
            };
            let text = self.op(n.op()).text();
            let mut defs: Vec<(Field, ValueId, crate::api::Locality)> = Vec::with_capacity(r.defs.len());
            for d in r.defs.iter().filter(|_| text) {
                if !self.seed_carries(d.f, d.value) {
                    continue;
                }
                // (the last of a field's definitions, as the commit files
                // them: one a field at the node's place)
                defs.retain(|x| x.0 != d.f);
                defs.push((d.f, d.value, d.loc));
            }
            let seed = Seed {
                defs,
                brackets: text.then(|| r.effect.brackets()),
                output: Some(r.output),
            };
            let k = self.seed_key(now.0, &now.1);
            by.entry(k)
                .and_modify(|e| {
                    if e.as_ref() != Some(&seed) {
                        *e = None;
                    }
                })
                .or_insert(Some(seed));
        }
        by.into_iter().filter_map(|(k, s)| Some((k, s?))).collect()
    }

    /// Runs on `threads` workers until nothing is dirty or running.
    pub fn evaluate(&self, threads: usize) -> Result<Report, EvalError> {
        self.evaluate_with(threads, None)
    }

    pub fn evaluate_sequential(&self) -> Result<Report, EvalError> {
        self.evaluate(1)
    }

    /// `evaluate`, then `src.absorb` while it gives edits; one report for
    /// all of it.
    pub fn evaluate_absorbing(&self, threads: usize, src: &mut (dyn EditSource + Send)) -> Result<Report, EvalError> {
        self.evaluate_with(threads, Some(src))
    }

    /// The evaluation on a thread of the engine's own, with the stack every
    /// run is given ([`crate::WORKER_STACK`]): the caller's thread, whose
    /// stack the engine does not choose (std's 2 MiB for a spawned one),
    /// only waits. Runs nest as deep as their client lets them (TeX: 10000
    /// expansions), at 1 thread as at 16.
    fn evaluate_with(&self, threads: usize, src: Option<&mut (dyn EditSource + Send)>) -> Result<Report, EvalError> {
        if ENGINE_STACK.with(std::cell::Cell::get) {
            return self.evaluate_here(threads, src);
        }
        // (a thread of the crew's, `crate::crew`: the same one or another
        // whose caches an earlier evaluation left warm, never a new one
        // per evaluation; marked for the evaluation alone, its thread
        // going on to other jobs after it)
        let mut out = None;
        crate::crew::scope(|s| {
            s.spawn(|| {
                struct Unmark;
                impl Drop for Unmark {
                    fn drop(&mut self) {
                        ENGINE_STACK.with(|f| f.set(false));
                    }
                }
                ENGINE_STACK.with(|f| f.set(true));
                let _unmark = Unmark;
                out = Some(self.evaluate_here(threads, src));
            });
        });
        out.expect("the evaluation ended")
    }

    fn evaluate_here(
        &self,
        threads: usize,
        mut src: Option<&mut (dyn EditSource + Send)>,
    ) -> Result<Report, EvalError> {
        let t0 = Instant::now();
        if self.busy.fetch_add(1, Ordering::SeqCst) & COLLECTING != 0 {
            self.busy.fetch_sub(1, Ordering::SeqCst);
            panic!("an evaluation begun while Engine::collect runs");
        }
        let _busy = Unbusy(&self.busy, 1);
        let n = threads.max(1);
        let mut all: Vec<crate::sched::Worker> = Vec::new();
        if self.repair.swap(false, Ordering::AcqRel) {
            self.repair_line();
        }
        // (an edit's: the first runs of the text before it say little of its)
        if self.epoch.load(Ordering::Acquire) > 0 && !self.anew.load(Ordering::Acquire) {
            self.keep_first_runs(false);
        }
        loop {
            let epoch = self.epoch.fetch_add(1, Ordering::AcqRel) + 1;
            // (PHITEX_CLEAN_HOLDS=1, a measure: the edit's holds on a
            // clean build too)
            let clean_holds = std::env::var_os("PHITEX_CLEAN_HOLDS");
            let ch = |v: &str| clean_holds.as_ref().is_some_and(|x| x == v);
            // (a build anew is a clean one: no edit's holds)
            let anew = self.anew.load(Ordering::Acquire);
            let edit = epoch > 1 && !anew;
            self.holds_on.store(edit || ch("1") || ch("3"), Ordering::Release);
            // (=3: the holds, but a node never run is no mover on a
            // clean build, only one whose commit moved a read of its
            // chain, `sched::note_move`)
            self.created_movers.store(edit || ch("1"), Ordering::Release);
            // (=2: only a run again waits, for an open source it read
            // that moved a reader, `sched::hold_for`)
            self.rerun_holds
                .store(clean_holds.as_ref().is_some_and(|x| x == "2"), Ordering::Release);
            self.final_gen.fetch_add(1, Ordering::AcqRel);
            let (pool, workers) = Pool::new(n, epoch, self.limits(), self.collect_mark.load(Ordering::SeqCst));
            let mut seed = self.take_pending(&workers[0]);
            // (a node that runs only when the line is quiet waits for it)
            seed.retain(|&n| !pool.defer(self, n));
            // (in position order, as the blocks run: a node inserted before
            // others runs with them, not after every node pushed)
            commit::sort_by_label(self, &mut seed);
            // (an edit's few nodes: on the first worker's queue, the others
            // woken only if they wait there, as for any node a commit queues.
            // Dealt out, an edit's two nodes began on two threads wherever
            // they read one another. A first evaluation's pieces are dealt
            // out in TeX's order, a few at a time, each worker running its
            // few in order: on one queue each idle worker took the next
            // piece while the one before it ran, so every piece ran first on
            // a state without its predecessor's definitions, and a piece that
            // read on into its siblings did so on a prefix whose nodes had
            // all run once on such states (a paragraph met `\open` new and
            // `\close` old and read on through 21 siblings, 63 of them run
            // again; the pieces after a fatal error ran on 7 workers))
            if n > 1 && epoch > 1 && seed.len() < crate::sched::BLOCK_MIN {
                workers[0].ready_all(self, &seed);
            } else if !seed.is_empty() {
                // (`Worker::deal`: dealt as one block a worker, an eighth of
                // the text each at -j8, the front of the text moved at one
                // worker's pace, the one that also ran the page layer's
                // chain behind it: para4000's pages fired 45 of 692 while
                // the text ran, then alone, half of the -j8 build, accl
                // 28297; docs/note-par-2026-11-13.md)
                workers[0].deal(self, &seed);
                for w in &workers {
                    w.take_dealt();
                }
            }
            // (the trait object's lifetime shortened for the reborrow, which
            // `as_deref_mut` cannot)
            #[allow(clippy::option_as_ref_deref)]
            let workers = pool.run(self, workers, src.as_mut().map(|s| -> &mut dyn EditSource { &mut **s }))?;
            // a run that panicked: a failure if what it read still holds
            // now the line is quiet, else run again with the rest pending
            let panicked: Vec<_> = workers
                .iter()
                .flat_map(|w| std::mem::take(&mut w.log.lock().panicked))
                .collect();
            if crate::sched::run_log() && !panicked.is_empty() {
                let commits: u64 = workers.iter().map(|w| w.commits.load(Ordering::Relaxed)).sum();
                eprintln!(
                    "defuse: a pass ended with {} panicked runs (nodes {:?}) and {commits} commits",
                    panicked.len(),
                    panicked.iter().map(|p| p.0.raw()).collect::<Vec<_>>()
                );
            }
            pool.drop_trials(self);
            all.extend(workers);
            if panicked.is_empty() {
                break;
            }
            if let Some((node, _, op, message)) = panicked.iter().find(|(x, reads, _, _)| {
                // (a read that panics when answered again, a client's
                // fold broken since: not one that holds, so the node runs
                // again and its run says)
                reads.iter().all(|rd| {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        read::holds(self, self.node(*x), rd, &mut read::FoldMemo::new())
                    }))
                    .unwrap_or(false)
                })
            }) {
                if std::env::var_os("PHITEX_END_CHECK").is_some() {
                    for l in self.unheld().into_iter().chain(self.misplaced()) {
                        eprintln!("end-check: {l}");
                    }
                }
                crate::start::line_out(self);
                crate::start::given_up(self);
                return Err(EvalError::OpPanicked {
                    node: *node,
                    op,
                    message: message.clone(),
                });
            }
        }
        let workers = all;
        self.anew.store(false, Ordering::Release);
        crate::start::end(self);
        self.anew_free.store(false, Ordering::Release);
        if stale_audit_on() {
            for line in self.stale_audit() {
                eprintln!("defuse stale-audit: {line}");
            }
        }
        // (debug: settled, every clean node's reads of its siblings hold)
        #[cfg(debug_assertions)]
        crate::commit::assert_siblings_hold(self);
        // (debug, observe: settled, the claims partition the siblings)
        #[cfg(any(debug_assertions, feature = "observe"))]
        {
            let lines = crate::commit::claims_breaches(self);
            for l in &lines {
                eprintln!("claims: {l}");
            }
            assert!(
                lines.is_empty(),
                "{} breaches of the claims at a settled evaluation's end",
                lines.len()
            );
        }
        self.sweep_begin();
        let swept = self.sweep_end();
        let mut rep = Report {
            readers_swept: swept,
            scanned: self.scanned.swap(0, Ordering::Relaxed),
            range_stepped: self.ranges.stepped.swap(0, Ordering::Relaxed),
            commits_at_once: self.commit_peak.swap(0, Ordering::Relaxed),
            collections: workers
                .iter()
                .flat_map(|w| std::mem::take(&mut w.log.lock().collections))
                .collect(),
            ..Report::default()
        };
        let mut by_op: FxHashMap<OpId, u64> = FxHashMap::default();
        let mut placed: FxHashMap<OpId, u64> = FxHashMap::default();
        let mut moved: FxHashMap<OpId, u64> = FxHashMap::default();
        let mut wasted: FxHashMap<OpId, u64> = FxHashMap::default();
        let mut commit_by: FxHashMap<OpId, (u64, u64)> = FxHashMap::default();
        let mut rbf: FxHashMap<Field, u64> = FxHashMap::default();
        let mut pbf: FxHashMap<Field, u64> = FxHashMap::default();
        self.judge_predictions(&mut rep, &mut pbf);
        let load = |c: &AtomicU64| c.load(Ordering::Relaxed);
        for w in &workers {
            rep.nodes_run += load(&w.nodes_run);
            rep.runs += load(&w.runs);
            rep.refuted_nodes += load(&w.refuted_nodes);
            rep.resumed += load(&w.resumed);
            rep.parks += load(&w.parks);
            rep.waits += load(&w.waits);
            rep.stale_panics += load(&w.stale_panics);
            rep.stopped_stale += load(&w.stopped_stale);
            rep.ticks += load(&w.ticks);
            rep.wasted_ns += load(&w.wasted_ns);
            rep.predictions_confirmed += load(&w.predictions_confirmed);
            rep.relative_resolved += load(&w.relative_resolved);
            rep.walked += load(&w.walked);
            rep.scope_asked += load(&w.scope_asked);
            rep.shaped += load(&w.shaped);
            rep.commits += load(&w.commits);
            rep.final_reruns = rep
                .final_reruns
                .max(u32::try_from(load(&w.final_max)).unwrap_or(u32::MAX));
            rep.steals += load(&w.steals);
            rep.held_deferred += load(&w.held_deferred);
            rep.held_fired += load(&w.held_fired);
            rep.held_passes = rep
                .held_passes
                .max(u32::try_from(load(&w.held_passes)).unwrap_or(u32::MAX));
            rep.times.op_ns += load(&w.op_ns);
            rep.times.wasted_ns += load(&w.wasted_ns);
            rep.times.commit_ns += load(&w.commit_ns);
            rep.times.commit_max_cpu_ns = rep.times.commit_max_cpu_ns.max(load(&w.commit_max_cpu_ns));
            rep.times.commit_allocs += load(&w.commit_allocs);
            rep.times.commit_frees += load(&w.commit_frees);
            if load(&w.commit_max_ns) > rep.times.commit_max_ns {
                rep.times.commit_max_ns = load(&w.commit_max_ns);
                rep.commit_max_node = Some(NodeId(load(&w.commit_max_node)));
            }
            rep.times.reask_ns += load(&w.reask_ns);
            rep.times.idle_ns += load(&w.idle_ns);
            rep.times.lock_wait_ns += load(&w.lock_wait_ns);
            rep.times.lock_wait_max_ns = rep.times.lock_wait_max_ns.max(load(&w.lock_wait_max_ns));
            let mut log = w.log.lock();
            for (op, k) in log.runs_by_op.drain() {
                *by_op.entry(op).or_default() += k;
            }
            for (op, k) in log.placed_by_op.drain() {
                *placed.entry(op).or_default() += k;
            }
            rep.placements_moved += std::mem::take(&mut log.placements_moved);
            for (op, k) in log.moved_by_op.drain() {
                *moved.entry(op).or_default() += k;
            }
            for (op, k) in log.wasted_by_op.drain() {
                *wasted.entry(op).or_default() += k;
            }
            for (op, (t, k)) in log.commit_by_op.drain() {
                let e = commit_by.entry(op).or_default();
                e.0 += t;
                e.1 += k;
            }
            rep.rerun_causes.append(&mut log.causes);
            rep.stood.append(&mut log.stood);
            rep.capped.append(&mut log.capped);
            for (f, k) in log.refuted_by_field.drain() {
                *rbf.entry(f).or_default() += k;
            }
            rep.run_times.append(&mut log.run_times);
        }
        rep.passes = rep.final_reruns + 1;
        if crate::obs::rc_on() {
            crate::obs::runcost_report(self);
        }
        if crate::obs::enabled() {
            crate::obs::log_flush();
        }
        rep.absorbed = workers
            .iter()
            .flat_map(|w| std::mem::take(&mut w.log.lock().absorbed))
            .collect();
        let starts: Vec<u64> = workers
            .iter()
            .flat_map(|w| std::mem::take(&mut w.log.lock().pass_starts))
            .collect();
        let mut at = 0;
        for s in starts.into_iter().chain([rep.runs]) {
            rep.pass_runs.push(s.saturating_sub(at));
            at = s;
        }
        rep.capped.sort_unstable();
        rep.capped.dedup();
        rep.first_runs = rep.nodes_run.saturating_sub(rep.refuted_nodes);
        rep.runs_by_op = by_op.into_iter().map(|(op, k)| (self.op(op).name(), k)).collect();
        rep.runs_by_op.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        rep.placed_by_op = placed.into_iter().map(|(op, k)| (self.op(op).name(), k)).collect();
        rep.placed_by_op.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        rep.placements_moved_by_op = moved.into_iter().map(|(op, k)| (self.op(op).name(), k)).collect();
        rep.placements_moved_by_op
            .sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        rep.wasted_by_op = wasted.into_iter().map(|(op, k)| (self.op(op).name(), k)).collect();
        rep.wasted_by_op.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        rep.runs_wasted = rep.wasted_by_op.iter().map(|x| x.1).sum();
        rep.commit_by_op = commit_by
            .into_iter()
            .map(|(op, (t, k))| (self.op(op).name(), t, k))
            .collect();
        rep.commit_by_op.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        rep.refuted_by_field = rbf.into_iter().collect();
        rep.predictions_refuted_by_field = pbf.into_iter().collect();
        rep.predictions_refuted_by_field.sort_by_key(|x| std::cmp::Reverse(x.1));
        rep.refuted_by_field.sort_by_key(|x| std::cmp::Reverse(x.1));
        rep.segments = self.order.count();
        rep.version = self.version.load(Ordering::Acquire);
        rep.edits = self.stats.edits.swap(0, Ordering::AcqRel);
        let last = workers
            .iter()
            .filter(|w| load(&w.last_commit) != u64::MAX)
            .max_by_key(|w| load(&w.last_done))
            .map_or(u64::MAX, |w| load(&w.last_commit));
        self.last_commit.store(last, Ordering::Release);
        let chain = self.critical_chain();
        rep.realised_critical_path = u32::try_from(chain.len()).unwrap_or(u32::MAX);
        rep.realised_critical_time = Duration::from_nanos(
            chain
                .iter()
                .map(|(n, _)| self.node(*n).run_ns.load(Ordering::Relaxed))
                .sum(),
        );
        rep.times.wall_ns = ns(t0);
        *self.last_report.lock() = Some(rep.clone());
        Ok(rep)
    }

    /// After a panic outside a run (a client's monoid, projection or
    /// hook at a commit or a walk): what the commit cut short left is put
    /// right before the next evaluation runs anything. Its products stand
    /// filed, but the walks that re-ask their readers, the queueing of
    /// its placements and the removal of those it no longer places may
    /// not have happened. Every node not run since it was made dirty is
    /// pending again, every reader whose answer moved is marked, every
    /// relation is computed from its input again, and every node whose
    /// placer no longer holds it is removed. A look at every node and
    /// read, once per panic; a check that panics again marks its reader.
    fn repair_line(&self) {
        let wake = || Wake {
            by: None,
            cause: Cause::Structure,
            at_ns: self.now_ns(),
        };
        let mut stray = Vec::new();
        for i in 0..self.nodes.len() {
            let Some(node) = self.nodes.get(i) else {
                continue;
            };
            match node.state() {
                State::Gone | State::Inert | State::RunningInert => continue,
                State::Dirty | State::Running | State::RunningDirty => {
                    node.set_state(State::Dirty);
                    self.pend(node.id);
                }
                State::Clean => {
                    let Some(r) = node.run_record() else {
                        continue;
                    };
                    let moved = r.reads.iter().any(|rd| {
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            answer(self, node, rd.kind(), rd.path()) != rd.seen()
                        }))
                        .unwrap_or(true)
                    });
                    if moved {
                        mark_dirty(self, None, node, wake());
                    }
                    for d in &r.defs {
                        if let Some(c) = d.rel
                            && commit::settle_rel(self, d.f, node.id, c)
                        {
                            let mut st = CommitStats::default();
                            commit::reask(self, None, d.f, node.pos_hint(), node.seg_hint(), node.id, &mut st);
                            self.note_stats(None, &st);
                        }
                    }
                }
            }
            if let Some(p) = node.parent
                && !self.node(p).record().is_some_and(|r| r.placed.contains(&node.id))
            {
                stray.push(node.clone());
            }
        }
        for n in stray {
            unfile(self, None, &n);
        }
    }

    pub fn is_live(&self, node: NodeId) -> bool {
        self.nodes
            .get(usize::try_from(node.raw()).unwrap_or(usize::MAX))
            .is_some_and(|n| n.state() != State::Gone)
    }

    /// (measure) What the line holds besides values: reader records filed
    /// in segments (all, and those still standing for their node), and the
    /// run records' reads, definitions and contributions of the nodes alive
    /// and of those gone.
    pub fn footprint(&self) -> String {
        let (filed, standing, fields) = self.reader_records();
        let (mut live, mut gone) = ([0usize; 5], [0usize; 5]);
        for i in 0..self.nodes.len() {
            let Some(n) = self.nodes.get(i) else { continue };
            let t = if n.state() == State::Gone { &mut gone } else { &mut live };
            t[0] += 1;
            if let Some(r) = n.record() {
                t[1] += r.reads.len();
                t[2] += r.defs.len();
                t[3] += r.contribs.len();
                t[4] += r.reads.bytes();
            }
        }
        format!(
            "readers filed {filed} ({standing} standing) over {fields} segment fields; nodes alive {} (reads {} in {} MB, defs {}, contribs {}), gone {} (reads {}, defs {}, contribs {})",
            live[0],
            live[1],
            live[4] >> 20,
            live[2],
            live[3],
            gone[0],
            gone[1],
            gone[2],
            gone[3]
        )
    }

    /// (measure) The reader records filed in segments, those still
    /// standing for their node, and the segments' fields read.
    /// Every value the engine holds: the nodes' arguments and their last
    /// records (output, definitions, contributions, what each read saw),
    /// the segments' definitions, readers, contributions and sums, the
    /// range, final and environment readers, the environment, the paths'
    /// steps, the memo of applications, and the fields named anywhere.
    pub(crate) fn roots(&self, keep: &mut dyn FnMut(ValueId)) {
        for &(_, f, x, _) in self.pred_pending.lock().iter() {
            keep(f.0);
            keep(x);
        }
        let step = |s: &Step, keep: &mut dyn FnMut(ValueId)| match *s {
            Step::Key(x)
            | Step::Has(x)
            | Step::Eq(x)
            | Step::Cmp(x)
            | Step::Within(x)
            | Step::Derived(x)
            | Step::Names(x)
            | Step::Indices(x)
            | Step::Keys(x)
            | Step::Rank(x)
            | Step::Ranks(x) => keep(x),
            _ => {}
        };
        if let Some(g) = self.front.given.read().as_ref() {
            g.roots(keep);
        }
        for (f, &x) in self.front.finals.read().iter() {
            keep(f.0);
            x.into_iter().for_each(&mut *keep);
        }
        for i in 0..self.nodes.len() {
            let Some(n) = self.nodes.get(i) else { continue };
            n.text.read().iter().for_each(|&x| keep(x));
            if let Some(r) = n.last.lock().as_ref() {
                r.roots(keep);
            }
            if let Some(s) = n.start.lock().as_ref() {
                s.roots(keep);
            }
            // (and the record the last commit replaced, which a run takes
            // again where every read of it gives what it gave,
            // `Ctx::prior_run_stands`: its output, definitions and
            // contributions become the node's again. Left out, a
            // collection freed what it alone held, and the run that took
            // it put freed ids on the line: the biblatex manual at -j4,
            // a finisher's or a piece's values "used after its collection"
            // in an observe build, no output file or a hang in a release
            // one)
            if let Some(r) = n.prior.lock().as_ref() {
                r.roots(keep);
            }
            // (and a run made ahead of its turn, which that turn may take)
            if let crate::node::Trial::Made(m) = &*n.trial.lock() {
                m.roots(keep);
            }
            // (the predictions' relations its placer's walk still owes,
            // `commit::settle_predictions`: an append's items there may be
            // a record's its own commit has replaced since)
            for &(f, rel) in n.owed.lock().iter() {
                keep(f.0);
                if let Some(crate::Rel::Append(x)) = rel {
                    keep(x);
                }
            }
            for (f, _, r) in n.bounded.lock().iter() {
                keep(f.0);
                if crate::segment::live(self, r.node, r.serial) {
                    r.seen.iter().for_each(|&(_, x)| x.into_iter().for_each(&mut *keep));
                }
            }
            n.stopped.lock().iter().for_each(|&(f, _)| keep(f.0));
            n.foreign.lock().fields.iter().for_each(|g| keep(g.0));
            for (g, r) in &n.foreign.lock().witness {
                keep(g.0);
                if crate::segment::live(self, r.node(), r.serial) {
                    r.seen().into_iter().for_each(&mut *keep);
                }
            }
        }
        for sid in self.order.all() {
            let inner = self.seg(sid).inner.read();
            for (f, m) in &inner.defs {
                keep(f.0);
                m.values().for_each(|d| {
                    keep(d.value);
                    if let Some(crate::Rel::Append(x)) = d.rel {
                        keep(x);
                    }
                });
            }
            inner.guarded.keys().for_each(|f| keep(f.0));
            for (f, m) in &inner.contribs {
                keep(f.0);
                m.values().for_each(|&x| keep(x));
            }
            for (f, &x) in &inner.sums {
                keep(f.0);
                keep(x);
            }
            for (f, _, r) in &inner.stops {
                keep(f.0);
                r.seen.iter().for_each(|&(_, x)| x.into_iter().for_each(&mut *keep));
            }
        }
        self.ranges.roots(self, keep);
        for (f, x) in self.env.values.read().iter() {
            keep(f.0);
            if let Some(x) = *x {
                keep(x);
            }
        }
        for i in 0..self.paths.steps.len() {
            if let Some(ss) = self.paths.steps.get(i) {
                ss.iter().for_each(|s| step(s, keep));
            }
        }
        for ((_, a), &x) in self.memo.read().iter() {
            a.iter().for_each(|&y| keep(y));
            keep(x);
        }
        self.monoids.read().by_field.keys().for_each(|f| keep(f.0));
        self.shapes.read().keys().for_each(|(_, f)| keep(f.0));
        keep(self.depth_field.0);
        for r in self.front.first.lock().values() {
            r.roots(keep);
        }
        // (what marked nodes settled with, not taken yet: an output since
        // superseded on its node is in the client's next take)
        self.settled.lock().iter().for_each(|s| keep(s.output));
    }

    /// Frees the values nothing holds ([`Values::collect`]): the engine's
    /// own ([`Engine::roots`]) and what each operation says its client
    /// holds ([`Operation::roots`]). Only where nothing runs: between
    /// evaluations, or with every worker at the collection's barrier.
    /// Panics during an evaluation, which collects at its barrier
    /// (`Limits::collect_at_bytes`): its tasks read lists unpinned.
    pub fn collect(&self) -> Collected {
        assert!(
            self.busy
                .compare_exchange(0, COLLECTING, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok(),
            "Engine::collect during an evaluation: a collection runs between evaluations or at an evaluation's barrier (Limits::collect_at_bytes)"
        );
        let _busy = Unbusy(&self.busy, COLLECTING);
        self.collect_with(Vec::new())
    }

    /// The barrier's collection ([`Engine::collect_with`]), when this
    /// evaluation is the only one running (None: another began meanwhile,
    /// whose tasks the barrier does not stop).
    pub(crate) fn collect_at_barrier(&self, extra: Vec<ValueId>) -> Option<Collected> {
        self.busy
            .compare_exchange(1, 1 | COLLECTING, Ordering::SeqCst, Ordering::SeqCst)
            .ok()?;
        let _busy = Unbusy(&self.busy, COLLECTING);
        Some(self.collect_with(extra))
    }

    /// [`Engine::collect`], with `extra` roots the caller holds (an edit
    /// source's, `EditSource::roots`).
    pub(crate) fn collect_with(&self, extra: Vec<ValueId>) -> Collected {
        let _alone = self.beside.write().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.values.collect(&mut |keep: &mut dyn FnMut(ValueId)| {
            extra.iter().for_each(|&x| keep(x));
            self.roots(keep);
            for i in 0..self.ops.len() {
                if let Some(op) = self.ops.get(i) {
                    op.roots(self, keep);
                }
            }
        })
    }

    /// The segments' sets of fields read at their nodes counted again
    /// (`guard::recount`), the fields no record reads there now taken
    /// out of them and of the readers' index, and each node's foreign
    /// readers and witnesses that no longer read at it dropped, once the
    /// reads of records replaced since the last outnumber those it left. A
    /// field left in a set costs a walk a scan of that segment's nodes, no
    /// answer. Each segment on its own, under its lock, where a read
    /// anchored in it is filed too: a commit beside it installs its record
    /// first and files its reads after, so the sweep either finds the record
    /// reading there or comes before the filing
    /// (docs/spec-guard-reads.md §4).
    ///
    /// Begun here, where a pass begins, and made by the workers that have
    /// nothing to run ([`Engine::sweep_some`]); what is left of it when the
    /// evaluation ends, by [`Engine::sweep_end`].
    pub(crate) fn sweep_begin(&self) -> bool {
        let mut todo = self.to_sweep.lock();
        // (a sweep costs every record's reads: only once the replaced
        // ones outnumber those the last sweep counted, so it costs each
        // replaced read a few looks, and an edit of a few nodes nothing)
        let stale = self.stale_reads.load(Ordering::Relaxed);
        if !todo.is_empty() || stale < (1 << 16).max(self.swept_left.load(Ordering::Relaxed)) {
            return false;
        }
        self.stale_reads.store(0, Ordering::Relaxed);
        self.swept_left.store(0, Ordering::Relaxed);
        *todo = self.order.all();
        true
    }

    /// One segment of the sweep begun swept; none left: false.
    pub(crate) fn sweep_some(&self) -> bool {
        let Some(sid) = self.to_sweep.lock().pop() else {
            return false;
        };
        let t = std::time::Instant::now();
        let (dropped, left) = self.sweep_segment(sid);
        self.swept.fetch_add(dropped as u64, Ordering::Relaxed);
        self.swept_left.fetch_add(left as u64, Ordering::Relaxed);
        crate::obs::task("sweep", t);
        true
    }

    /// What is left of the sweep begun swept here; what it all dropped.
    pub(crate) fn sweep_end(&self) -> u64 {
        while self.sweep_some() {}
        self.swept.swap(0, Ordering::Relaxed)
    }

    /// [`Engine::sweep_begin`]'s work on segment `sid`: what it dropped, and
    /// the reads of the records its nodes have.
    fn sweep_segment(&self, sid: SegId) -> (usize, usize) {
        let (mut dropped, mut left) = (0, 0);
        {
            let s = self.seg(sid);
            let mut inner = s.inner.write();
            // (only where half its nodes' records were replaced since it
            // was counted: an edit's sweep costs the segments it touched)
            if (inner.replaced as usize) * 2 < inner.nodes.len().max(1) {
                let n = inner.stops.len();
                inner
                    .stops
                    .retain(|(_, _, r)| crate::segment::live(self, r.node, r.serial));
                dropped += n - inner.stops.len();
                for &x in inner.nodes.values() {
                    left += self.node(x).record().map_or(0, |r| r.reads.len());
                }
                return (dropped, left);
            }
            let nodes: Vec<NodeId> = inner.nodes.values().copied().collect();
            for &x in &nodes {
                let n = self.node(x);
                // (its foreign readers that read at it no more, each record
                // looked at with no other node's lock held)
                // (and the fields they read at it, counted again)
                let rs: Vec<NodeId> = n.foreign.lock().readers.iter().copied().collect();
                let mut fields = crate::FxHashSet::default();
                let stale: Vec<NodeId> = rs
                    .into_iter()
                    .filter(|&r| {
                        let mut reads = false;
                        crate::guard::record_reads_at(self, x, r, &mut |g, _| {
                            reads = true;
                            fields.insert(g);
                        });
                        !reads
                    })
                    .collect();
                let mut fo = n.foreign.lock();
                for r in stale {
                    fo.readers.remove(&r);
                    dropped += 1;
                }
                fo.fields = fields;
                let k = fo.witness.len();
                fo.witness
                    .retain(|(_, r)| crate::segment::live(self, r.node(), r.serial));
                dropped += k - fo.witness.len();
                if fo.readers.capacity() > 2 * fo.readers.len() + 4 {
                    fo.readers.shrink_to_fit();
                }
                fo.witness.shrink_to_fit();
                drop(fo);
                left += n.record().map_or(0, |r| r.reads.len());
            }
            let (gone, new) = crate::guard::recount(self, &mut inner);
            dropped += gone.len();
            if inner.guarded.capacity() > 2 * inner.guarded.len() + 16 {
                inner.guarded.shrink_to_fit();
            }
            for f in gone {
                self.readers.remove(f, s.lo, s.id);
            }
            for f in new {
                self.readers.add(f, s.lo, s.id);
            }
            let n = inner.stops.len();
            inner
                .stops
                .retain(|(_, _, r)| crate::segment::live(self, r.node, r.serial));
            dropped += n - inner.stops.len();
        }
        (dropped, left)
    }

    /// (measure) The readers at the segments' nodes (their records' reads
    /// at positions, foreign readers' and witnesses), those standing (all
    /// of them: no record of an earlier run is filed), and the fields the
    /// segments' sets name.
    pub fn reader_records(&self) -> (usize, usize, usize) {
        let (mut filed, mut fields) = (0usize, 0usize);
        for sid in self.order.all() {
            let s = self.seg(sid);
            let inner = s.inner.read();
            fields += inner.guarded.len();
            for &x in inner.nodes.values() {
                crate::guard::readers_at(self, x, None, &mut |_, _| filed += 1);
            }
        }
        (filed, filed, fields)
    }

    /// What each live node's last run defined `f` to, in no order.
    /// A digest of the definitions of `f` filed now (each one's node and
    /// value, in order), from the segments the field's index lists, no
    /// node's record looked at: the same definitions, the same digest
    /// (a client's check that what it made of [`Engine::defined_by_live`]
    /// still holds, without a pass over every node).
    pub fn defs_digest(&self, f: Field) -> u64 {
        let mut h = crate::values::hash_words(0x6466_6473, &[f.0.raw()]);
        for sid in self.defs.between(f, Pos(0), Pos(u64::MAX)) {
            let seg = self.seg(sid);
            let inner = seg.inner.read();
            if let Some(m) = inner.defs.get(&f) {
                for (p, d) in m.iter() {
                    h = crate::values::hash_words(h, &[p.0, d.by.raw(), d.value.raw(), u64::from(d.multi)]);
                }
            }
        }
        h
    }

    pub fn defined_by_live(&self, f: Field) -> Vec<(NodeId, ValueId)> {
        (0..self.nodes.len())
            .filter_map(|i| self.nodes.get(i))
            .filter(|n| n.state() != State::Gone)
            .filter_map(|n| {
                let r = n.run_record()?;
                let x = r.defs.iter().rev().find(|d| d.f == f)?.value;
                Some((n.id, x))
            })
            .collect()
    }

    /// What the records a run may take again define `f` with and
    /// contribute to it, that are not the line's now: the ones the
    /// nodes' last commits replaced (`Node::prior`,
    /// `Ctx::prior_run_stands`), and the last ones of nodes out of the
    /// line (claimed, or to run); and what a run made ahead of its turn
    /// does (`Node::trial`), which that turn may take. Taken, their values
    /// are on the line (once more): a client that keeps things outside the
    /// store by what the line names keeps these too, at a collection
    /// between the trial and its turn as well.
    pub fn named_off_line(&self, f: Field) -> Vec<ValueId> {
        let mut out = Vec::new();
        for n in (0..self.nodes.len()).filter_map(|i| self.nodes.get(i)) {
            let state = n.state();
            if state == State::Gone {
                continue;
            }
            let last = n.last.lock().clone().filter(|_| state != State::Clean);
            let prior = n.prior.lock().clone();
            for r in last.iter().chain(&prior) {
                out.extend(r.defs.iter().filter(|d| d.f == f).map(|d| d.value));
                out.extend(r.contribs.iter().filter(|c| c.0 == f).map(|c| c.1));
            }
            if let crate::node::Trial::Made(m) = &*n.trial.lock() {
                let p = &m.product;
                out.extend(p.defs.iter().filter(|d| d.f == f).map(|d| d.value));
                out.extend(p.contribs.iter().filter(|c| c.0 == f).map(|c| c.1));
            }
        }
        out
    }

    pub fn live_nodes(&self) -> usize {
        (0..self.nodes.len())
            .filter(|&i| self.nodes.get(i).is_some_and(|n| n.state() != State::Gone))
            .count()
    }

    /// The unit's nodes in position order.
    pub fn order(&self, u: UnitId) -> Vec<NodeId> {
        let mut out = Vec::new();
        for sid in self.order.all() {
            let s = self.seg(sid);
            if s.unit != u {
                continue;
            }
            out.extend(s.inner.read().nodes.values().copied());
        }
        out
    }

    pub fn node_info(&self, n: NodeId) -> Option<NodeInfo> {
        let node = self.nodes.get(usize::try_from(n.raw()).ok()?)?;
        let state = match node.state() {
            State::Gone => return None,
            State::Inert | State::RunningInert => NodeState::Inert,
            State::Clean => NodeState::Done,
            State::Dirty | State::Running | State::RunningDirty => NodeState::Dirty,
        };
        Some(NodeInfo {
            op: self.op(node.op()).name(),
            args: node.args().to_vec(),
            unit: node.unit,
            parent: node.parent,
            state,
            claimer: node.claimer(),
        })
    }

    /// Marks a node for `take_settled`.
    pub fn mark(&self, n: NodeId) {
        if self.marked.write().insert(n) {
            self.marked_n.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn unmark(&self, n: NodeId) {
        if self.marked.write().remove(&n) {
            self.marked_n.fetch_sub(1, Ordering::Relaxed);
        }
    }

    /// Marked nodes whose output settled since the last take.
    pub fn take_settled(&self) -> Vec<Settled> {
        std::mem::take(&mut *self.settled.lock())
    }

    /// The nodes the line holds as done whose run read what no longer
    /// reaches them, with their reads: a re-ask lost. Asked with the line
    /// quiet (`PHITEX_STALE_AUDIT`, `profile`), where every done node's
    /// reads hold.
    pub fn stale_audit(&self) -> Vec<String> {
        let mut out = Vec::new();
        for i in 0..self.nodes.len() {
            let Some(node) = self.nodes.get(i) else { continue };
            if node.state() != State::Clean {
                continue;
            }
            let Some(r) = node.run_record() else { continue };
            let mut memo = read::FoldMemo::new();
            if r.reads.iter().all(|rd| read::holds(self, node, &rd, &mut memo)) {
                continue;
            }
            out.push(format!(
                "STALE {}{}",
                self.debug_node(node.id),
                self.debug_reads(node.id)
            ));
        }
        out
    }

    pub fn debug_reads(&self, n: NodeId) -> String {
        let node = self.node(n);
        let Some(r) = node.run_record() else {
            return format!("node {}: no run", n.raw());
        };
        let v = self.values();
        let mut out = String::new();
        for rd in r.reads.iter() {
            let now = answer(self, node, rd.kind(), rd.path());
            let show = |x: Option<ValueId>| x.map_or("none".to_owned(), |x| v.render(x));
            // (a field read: its name and the node whose definition reaches)
            let site = match rd.kind() {
                crate::node::ReadKind::Field {
                    f,
                    at: crate::node::Anchor::Me,
                } => format!(
                    " [{} by {:?}]",
                    v.render(f.0),
                    read::reaching_at(self, *f, n, false)
                        .and_then(|r| r.by)
                        .map(NodeId::raw)
                ),
                _ => String::new(),
            };
            out.push_str(&format!(
                "{:?} path {} seen {} now {}{}{site}\n",
                *rd.kind(),
                rd.path().0,
                show(rd.seen()),
                show(now),
                if now == rd.seen() { "" } else { " STALE" }
            ));
        }
        out
    }

    pub fn debug_node(&self, n: NodeId) -> String {
        let node = self.node(n);
        let v = self.values();
        let args: Vec<String> = node.args().iter().map(|&a| v.render(a)).collect();
        let mut out = format!(
            "node {} {} [{}] {:?} seg {} pos {} serial {} parent {:?}\n",
            n.raw(),
            self.op(node.op()).name(),
            args.join(", "),
            node.state(),
            node.seg_hint().0,
            node.pos_hint().0,
            node.serial.load(Ordering::Relaxed),
            node.parent.map(NodeId::raw)
        );
        if let Some(r) = node.record() {
            out.push_str(&format!(
                "  record {} provisional {} output {} effect {:?}\n",
                r.serial,
                r.provisional,
                v.render(r.output),
                r.effect
            ));
            for d in &r.defs {
                out.push_str(&format!(
                    "  def {} = {}{} {:?}\n",
                    v.render(d.f.0),
                    v.render(self.def_value(n, d.f).unwrap_or(d.value)),
                    d.rel.map(|c| format!(" (rel {c})")).unwrap_or_default(),
                    d.loc
                ));
            }
            for (f, x) in &r.contribs {
                out.push_str(&format!("  contrib {} += {}\n", v.render(f.0), v.render(*x)));
            }
            if !r.placed.is_empty() {
                let ps: Vec<String> = r.placed.iter().map(|p| p.raw().to_string()).collect();
                out.push_str(&format!("  placed [{}]\n", ps.join(", ")));
            }
            if r.claim > 0 {
                out.push_str(&format!("  claim {}\n", r.claim));
            }
        }
        out
    }

    /// Debug: every committed node run again, in line order, on the line
    /// as it stands, its product compared with its record (output,
    /// definitions, contributions, placements, claim); nothing is
    /// committed. A line per node whose run now differs: what a run made
    /// that its recorded reads do not account for.
    pub fn rerun_check(&self) -> Vec<String> {
        let v = self.values();
        let mut out = Vec::new();
        for i in 0..self.nodes.len() {
            let Some(node) = self.nodes.get(i) else {
                continue;
            };
            if node.state() != State::Clean {
                continue;
            }
            let Some(rec) = node.run_record() else {
                continue;
            };
            let op = self.op(node.op()).clone();
            // (`PHITEX_RERUN_CHECK=<op>`: only that operation's nodes)
            if let Ok(only) = std::env::var("PHITEX_RERUN_CHECK")
                && only != "1"
                && op.name() != only
            {
                continue;
            }
            let mut cx = crate::ctx::Ctx::new(self, None, node);
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| op.run(&mut cx)));
            let name = op.name();
            let Ok(Ok(x)) = r else {
                out.push(format!(
                    "node {} ({name}) stops or panics when run again",
                    node.id.raw()
                ));
                continue;
            };
            let p = cx.into_product(x);
            let mut why = Vec::new();
            if p.output != rec.output {
                why.push(format!(
                    "output {} was {}",
                    v.render(p.output).chars().take(200).collect::<String>(),
                    v.render(rec.output).chars().take(200).collect::<String>()
                ));
            }
            let defs = commit::dedup_defs(p.defs);
            for d in &defs {
                if d.rel.is_none()
                    && !rec
                        .defs
                        .iter()
                        .any(|e| e.f == d.f && e.loc == d.loc && e.value == d.value)
                {
                    why.push(format!(
                        "defines {} = {}",
                        v.render(d.f.0),
                        v.render(d.value).chars().take(200).collect::<String>()
                    ));
                }
            }
            for e in &rec.defs {
                if !defs.iter().any(|d| d.f == e.f && d.loc == e.loc) {
                    why.push(format!("no longer defines {}", v.render(e.f.0)));
                }
            }
            let cs = commit::combine_dups(self, p.contribs);
            for (f, x) in &cs {
                if !rec.contribs.iter().any(|(g, y)| g == f && y == x) {
                    let was = rec
                        .contribs
                        .iter()
                        .find(|(g, _)| g == f)
                        .map_or("none".to_owned(), |(_, y)| v.render(*y).chars().take(300).collect());
                    why.push(format!(
                        "contributes {} {} was {was}",
                        v.render(f.0),
                        v.render(*x).chars().take(300).collect::<String>()
                    ));
                }
            }
            let placed: Vec<(OpId, Vec<ValueId>)> = rec
                .placed
                .iter()
                .filter_map(|&c| self.placed_node(c))
                .map(|c| (c.op(), c.args().to_vec()))
                .collect();
            let now: Vec<(OpId, Vec<ValueId>)> = p
                .placements
                .iter()
                .map(|x| {
                    let (o, a) = x.key();
                    (o, a.to_vec())
                })
                .collect();
            if placed != now {
                why.push(format!("places {} nodes, recorded {}", now.len(), placed.len()));
            }
            if p.claim != rec.claim {
                why.push(format!("claims {} was {}", p.claim, rec.claim));
            }
            if !why.is_empty() {
                // (where the run again first read otherwise than the run
                // recorded: the read it took, the value, against the record's)
                let show = |r: Option<&crate::node::ReadRec>| {
                    r.map_or_else(
                        || "none".to_owned(),
                        |r| {
                            let f = &*r.kind().field().map_or(String::new(), |f| v.render(f.0));
                            let s = r
                                .seen()
                                .map_or_else(|| "-".to_owned(), |x| v.render(x).chars().take(120).collect::<String>());
                            format!("{f} {:?} seen {s}", *r.kind())
                        },
                    )
                };
                let recv: Vec<crate::node::ReadRec> = rec.reads.iter().collect();
                let k = (0..p.reads.len().max(recv.len())).find(|&k| match (p.reads.get(k), recv.get(k)) {
                    (Some(a), Some(b)) => {
                        a.seen() != b.seen() || format!("{:?}", *a.kind()) != format!("{:?}", *b.kind())
                    }
                    _ => true,
                });
                if let Some(k) = k {
                    why.push(format!(
                        "reads {} recorded {}: first apart at {k}: now {} | recorded {}",
                        p.reads.len(),
                        recv.len(),
                        show(p.reads.get(k)),
                        show(recv.get(k))
                    ));
                }
                // (as sets by kind: what only one of them read, or read
                // otherwise)
                let key = |r: &crate::node::ReadRec| format!("{:?}", *r.kind());
                let recd: FxHashMap<String, Option<ValueId>> = recv.iter().map(|r| (key(r), r.seen())).collect();
                let recr: FxHashMap<String, &crate::node::ReadRec> = recv.iter().map(|r| (key(r), r)).collect();
                let nowd: FxHashMap<String, Option<ValueId>> = p.reads.iter().map(|r| (key(r), r.seen())).collect();
                for r in &p.reads {
                    match recd.get(&key(r)) {
                        None => why.push(format!("only now: {}", show(Some(r)))),
                        Some(s) if *s != r.seen() => why.push(format!(
                            "read otherwise: {} | answer {} filed {} epoch {} now-epoch {} | recorded {}",
                            show(Some(r)),
                            recr.get(&key(r)).map_or("?", |x| {
                                let a = crate::read::answer(self, node, x.kind(), x.path());
                                if a == r.seen() {
                                    "as now"
                                } else if a == x.seen() {
                                    "as recorded"
                                } else {
                                    "neither"
                                }
                            }),
                            recr.get(&key(r)).is_some_and(|x| x.filed()),
                            recr.get(&key(r)).map_or(0, |x| x.epoch),
                            r.kind().field().map_or(0, |f| self.field_epoch(f)),
                            s.map_or_else(|| "-".to_owned(), |x| v.render(x).chars().take(120).collect())
                        )),
                        _ => {}
                    }
                }
                for r in &recv {
                    if !nowd.contains_key(&key(r)) {
                        why.push(format!("only recorded: {}", show(Some(r))));
                    }
                }
                out.push(format!("node {} ({name}): {}", node.id.raw(), why.join("; ")));
            }
        }
        out
    }

    /// What is said of a live node that stands before its anchor.
    ///
    /// A node placed after another stands after it: a placement's anchor is the
    /// node it was put after, `place_after`, and what moves the anchor moves
    /// what stands under it.
    fn before_its_anchor(&self, node: &Node) -> Option<String> {
        let held = |n: &Node| matches!(n.state(), State::Gone | State::Inert);
        let an = self.placed_node(node.anchor()?)?;
        if held(node) || held(an) || an.pos_hint() < node.pos_hint() {
            return None;
        }
        Some(format!(
            "node {} ({}, parent {:?}, slot {}) stands at {} before its anchor {} ({}, parent {:?}) at {}",
            node.id.raw(),
            self.op(node.op()).name(),
            node.parent.map(NodeId::raw),
            node.slot(),
            node.pos_hint().0,
            an.id.raw(),
            self.op(an.op()).name(),
            an.parent.map(NodeId::raw),
            an.pos_hint().0
        ))
    }

    /// Every live node that stands before its anchor (`PHITEX_END_CHECK`): no
    /// read says where a node was put.
    pub(crate) fn misplaced(&self) -> Vec<String> {
        (0..self.nodes.len())
            .filter_map(|i| self.nodes.get(i))
            .filter(|n| n.pos_hint() != Pos(0))
            .filter_map(|n| self.before_its_anchor(n))
            .collect()
    }

    /// Checks every recorded read against its current answer and every
    /// relation against its input: a line per violation. Empty after any
    /// evaluation, or the engine is wrong.
    pub fn check_invariants(&self) -> Vec<String> {
        let mut out = Vec::new();
        let v = self.values();
        // (each segment filed under every field it holds a definition or a
        // contribution of: a read passes over a segment the index lacks)
        for sid in self.order.all() {
            let s = self.seg(sid);
            let inner = s.inner.read();
            for (f, m) in &inner.defs {
                if !m.is_empty() && !self.defs.holds(*f, s.lo, s.id) {
                    out.push(format!(
                        "segment {} holds definitions of {} the index lacks",
                        sid.0,
                        v.render(f.0)
                    ));
                }
            }
            for (f, m) in &inner.contribs {
                if !m.is_empty() && !self.contribs.holds(*f, s.lo, s.id) {
                    out.push(format!(
                        "segment {} holds contributions to {} the index lacks",
                        sid.0,
                        v.render(f.0)
                    ));
                }
            }
        }
        // (each placer's placements as a set, made once)
        let mut held: FxHashMap<NodeId, FxHashSet<NodeId>> = FxHashMap::default();
        for i in 0..self.nodes.len() {
            let Some(node) = self.nodes.get(i) else {
                continue;
            };
            let n = node.id;
            // (a placed node stands only while its placer holds it)
            if node.state() != State::Gone
                && let Some(p) = node.parent
                && !held
                    .entry(p)
                    .or_insert_with(|| {
                        self.node(p)
                            .record()
                            .map(|r| r.placed.iter().copied().collect())
                            .unwrap_or_default()
                    })
                    .contains(&n)
            {
                out.push(format!(
                    "node {} is on the line, its placer {} holding it no more",
                    n.raw(),
                    p.raw()
                ));
            }
            // (a node taken is held by a claimer on the line that is not
            // taken itself: a node removed or taken claims nothing)
            if node.state() == State::Inert {
                match node.claimer().map(|c| self.node(c).state()) {
                    Some(State::Gone | State::Inert) | None => out.push(format!(
                        "node {} is taken, its claimer {} gone, taken or none",
                        n.raw(),
                        node.claimer().map_or(-1, |c| i64::try_from(c.raw()).unwrap_or(-1))
                    )),
                    _ => {}
                }
            }
            out.extend(self.before_its_anchor(node));
            match node.state() {
                State::Gone | State::Inert => continue,
                State::Dirty | State::Running | State::RunningDirty | State::RunningInert => {
                    out.push(format!("node {} is {:?} after the evaluation", n.raw(), node.state()));
                    continue;
                }
                State::Clean => {}
            }
            let Some(r) = node.run_record() else {
                out.push(format!("node {} is clean without a run", n.raw()));
                continue;
            };
            for rd in r.reads.iter() {
                let now = answer(self, node, rd.kind(), rd.path());
                if now != rd.seen() {
                    let site = match rd.kind() {
                        crate::node::ReadKind::Field {
                            f,
                            at: crate::node::Anchor::Me,
                        } => read::reaching_at(self, *f, n, false)
                            .and_then(|r| r.by)
                            .map_or(String::new(), |b| {
                                let bn = self.node(b);
                                let head = |x: NodeId| {
                                    self.debug_node(x).lines().next().unwrap_or("").chars().take(300).collect::<String>()
                                };
                                format!(
                                    " (by {} at {} seg {} serial {}; reader at {} seg {} serial {}; field {}; reader: {}; definer: {})",
                                    b.raw(),
                                    bn.pos_hint().0,
                                    bn.seg_hint().0,
                                    bn.serial.load(std::sync::atomic::Ordering::Relaxed),
                                    node.pos_hint().0,
                                    node.seg_hint().0,
                                    node.serial.load(std::sync::atomic::Ordering::Relaxed),
                                    v.render(f.0),
                                    head(n),
                                    head(b)
                                )
                            }),
                        crate::node::ReadKind::Fold { f, from, to, .. } => {
                            let head = |x: NodeId| {
                                self.debug_node(x).lines().next().unwrap_or("").chars().take(300).collect::<String>()
                            };
                            format!(
                                " (field {}; reader: {}; from: {}; to: {})",
                                v.render(f.0),
                                head(n),
                                from.map_or("-".to_owned(), head),
                                to.map_or("-".to_owned(), head)
                            )
                        }
                        _ => rd.kind().field().map_or(String::new(), |f| format!(" (field {})", v.render(f.0))),
                    };
                    out.push(format!(
                        "node {} ({}) read {:?} path {} saw {} but now {}{site}",
                        n.raw(),
                        self.op(node.op()).name(),
                        *rd.kind(),
                        rd.path().0,
                        rd.seen().map_or("none".to_owned(), |x| v.render(x)),
                        now.map_or("none".to_owned(), |x| v.render(x))
                    ));
                }
            }
            for d in &r.defs {
                if let Some(c) = d.rel {
                    let want = commit::rel_value_at(self, d.f, n, c);
                    let have = self.def_value(n, d.f);
                    if have != Some(want) {
                        out.push(format!(
                            "node {} relation {} {c}: holds {} but the input gives {}",
                            n.raw(),
                            v.render(d.f.0),
                            have.map_or("none".to_owned(), |x| v.render(x)),
                            v.render(want)
                        ));
                    }
                } else if !self.def_parts(n, d.f).contains(&d.value) {
                    out.push(format!(
                        "node {} definition {} is not filed as {}",
                        n.raw(),
                        v.render(d.f.0),
                        v.render(d.value)
                    ));
                }
            }
        }
        out
    }

    /// The realised chain of the last evaluation: from the last node to
    /// commit, each woken by the one before, with its cause.
    pub fn critical_chain(&self) -> Vec<(NodeId, Cause)> {
        let last = self.last_commit.load(Ordering::Acquire);
        if last == u64::MAX {
            return Vec::new();
        }
        self.chain_to(NodeId::from_raw(last))
    }

    /// The chain of wakes that ended at node `n`'s last run, as
    /// [`Engine::critical_chain`] gives it for the node that committed
    /// last: each node and what woke it, from the first.
    pub fn chain_to(&self, n: NodeId) -> Vec<(NodeId, Cause)> {
        let mut chain = Vec::new();
        let mut seen = FxHashSet::default();
        let mut cur = Some(n);
        while let Some(n) = cur {
            if !seen.insert(n) {
                break;
            }
            let Some(node) = self.nodes.get(usize::try_from(n.raw()).unwrap_or(usize::MAX)) else {
                break;
            };
            let (by, cause) = match &*node.woke.lock() {
                Some(w) => (w.by, w.cause.clone()),
                None => (None, Cause::Created { by: None }),
            };
            chain.push((n, cause));
            cur = by;
        }
        chain.reverse();
        chain
    }

    /// What a node's last record holds: its definitions, contributions,
    /// reads and placements, counted.
    pub fn record_sizes(&self, n: NodeId) -> Option<[usize; 4]> {
        let r = self.node(n).record()?;
        Some([r.defs.len(), r.contribs.len(), r.reads.len(), r.placed.len()])
    }

    /// The chain with each node's [run, commit, re-ask, gap-before] in ns.
    pub fn critical_chain_times(&self) -> Vec<(NodeId, [u64; 4])> {
        let chain = self.critical_chain();
        chain
            .iter()
            .map(|(n, _)| {
                let node = self.node(*n);
                let (run, commit, reask, done) = (
                    node.run_ns.load(Ordering::Relaxed),
                    node.commit_ns.load(Ordering::Relaxed),
                    node.reask_ns.load(Ordering::Relaxed),
                    node.done_ns.load(Ordering::Relaxed),
                );
                // from its wake to its run's start
                let woke_at = node.woke.lock().as_ref().map_or(0, |w| w.at_ns);
                let gap = done.saturating_sub(run + commit + reask).saturating_sub(woke_at);
                (*n, [run, commit, reask, gap])
            })
            .collect()
    }

    /// The chain with each node's height: how many woke it in turn.
    pub fn critical_chain_heights(&self) -> Vec<(NodeId, u32, Cause)> {
        self.critical_chain()
            .into_iter()
            .enumerate()
            .map(|(i, (n, c))| (n, u32::try_from(i).unwrap_or(u32::MAX), c))
            .collect()
    }

    /// The chain as (node, run ns, op name).
    pub fn realised_chain(&self) -> Vec<(NodeId, u64, String)> {
        self.critical_chain()
            .into_iter()
            .map(|(n, _)| {
                let node = self.node(n);
                (
                    n,
                    node.run_ns.load(Ordering::Relaxed),
                    self.op(node.op()).name().to_owned(),
                )
            })
            .collect()
    }

    /// Accepted, unused: no run audit in this core.
    pub fn set_run_audit(&self, _on: bool) {}

    /// The scope depth at a node: scopes open just before it (its closes
    /// not yet applied). For the client's diagnostics.
    pub fn depth_at(&self, n: NodeId) -> Option<u32> {
        read::depth_of(self, n)
    }
}

/// `PHITEX_STALE_AUDIT` (`profile`): [`Engine::stale_audit`] after every
/// evaluation, printed.
fn stale_audit_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    crate::obs::enabled()
        && *ON.get_or_init(|| std::env::var_os("PHITEX_STALE_AUDIT").is_some_and(|v| !v.is_empty() && v != "0"))
}

/// What reaches each node of the line of the fields it read, asked in the
/// line's order ([`Engine::starts_out`]): the answer for a field stands for
/// the nodes after until one defines it, or one ends a scope, which may bring
/// back any. The nodes of a text read much the same fields, a million times in
/// all, few of them defined between.
#[derive(Default)]
pub(crate) struct Reach {
    had: FxHashMap<Field, Option<crate::start::Defined>>,
}

impl Reach {
    /// What reaches `n` of `f`; `n` the node the line has been asked up to.
    fn at(&mut self, eng: &Engine, f: Field, n: &Node) -> Option<crate::start::Defined> {
        let ask = || reaching_at(eng, f, n.id, false).map(|x| (x.value, x.by));
        let x = *self.had.entry(f).or_insert_with(ask);
        debug_assert_eq!(x, ask(), "{} at node {}", eng.values.render(f.0), n.id.raw());
        x
    }

    /// `n`'s own definitions and brackets passed.
    fn past(&mut self, n: &Node) {
        if n.state() != State::Clean {
            return;
        }
        if n.has_brackets.load(Ordering::Acquire) {
            self.had.clear();
        } else if let Some(r) = n.run_record() {
            for d in &r.defs {
                self.had.remove(&d.f);
            }
        }
    }
}
