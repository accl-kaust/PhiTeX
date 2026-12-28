//! A node and what its last run left.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};

use crate::api::{Brackets, Cause, Effect, Locality, NodeId, OpId, PathId, Rel, UnitId};
use crate::index::RangeKey;
use crate::lock::{Lock, Mx};
use crate::order::{Pos, SegId};
use crate::segment::RangeReader;
use crate::values::{Field, ValueId};

/// A node's state: one byte, changed by compare-and-swap, so a re-ask never
/// takes a lock on the node.
#[repr(u8)]
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(crate) enum State {
    /// Ran; nothing it read has changed since.
    Clean = 0,
    /// To run: on a worker's deque or the injector.
    Dirty = 1,
    Running = 2,
    /// Re-asked while running: its run commits, then it runs again. Its
    /// reads return `Stop` from the moment it is marked.
    RunningDirty = 3,
    /// Taken by a claim.
    Inert = 4,
    /// Removed: unfiled, never run again.
    Gone = 5,
    /// Taken by a claim while a run of it is in progress: its reads return
    /// `Stop`, its commit files nothing, and its worker makes it `Inert`;
    /// given back meanwhile, it is `RunningDirty`, run again by that worker,
    /// never by a second one beside it.
    RunningInert = 6,
}

pub(crate) struct Node {
    pub(crate) id: NodeId,
    pub(crate) unit: UnitId,
    /// Its operation and arguments: its text, swapped by an edit
    /// (`Engine::replace`), cloned by a read.
    pub(crate) op: AtomicU32,
    pub(crate) text: Lock<Arc<[ValueId]>>,
    pub(crate) parent: Option<NodeId>,
    /// Its parent's depth plus one; 0 for a node with no parent. An
    /// ancestor sits that many steps above it, found without a walk
    /// to the line's top (`read::SiblingParents`).
    pub(crate) depth: u32,
    /// Its segment and label, written under the owning segment's write
    /// lock (a relabel, a split), read under its read lock. A lock-free read
    /// (`pos_hint`) is good enough to find the segment to lock.
    pub(crate) seg: AtomicU32,
    pub(crate) pos: AtomicU64,
    pub(crate) state: AtomicU8,
    /// Its commit has filed its reads and answered them under its lock and
    /// it is still `Running`: a walk that finds one of them changed marks it
    /// as `sched::mark_dirty` does.
    pub(crate) committing: AtomicBool,
    /// A `next` reader was filed as stopped here while the node ran
    /// (`commit::file_stop`): its commit may have taken its stops before
    /// that filing, so the end of the run takes them again
    /// (`commit::reask_late_stops`).
    pub(crate) late_stops: AtomicBool,
    /// Runs in this evaluation (`Limits::runs_per_node`), the evaluation
    /// they count in.
    pub(crate) runs: AtomicU32,
    pub(crate) run_epoch: AtomicU64,
    /// Its runs in this evaluation that were not resumptions
    /// (`Report::resumed`): a second one is a refuted node.
    pub(crate) reruns: AtomicU32,
    /// The field its last commit's run parked on (`Ctx::parked_on`).
    pub(crate) parked_on: Mx<Option<Field>>,
    /// Bumped at each commit; a reader record carrying an older serial is
    /// stale and dropped when met, so a commit never visits other segments
    /// to retract its node's old reads. Zero: never committed.
    pub(crate) serial: AtomicU32,
    /// What the last commit left, diffed against by the next; a record
    /// filed before any run (`provisional`) holds predictions only.
    pub(crate) last: Mx<Option<Arc<RunRecord>>>,
    /// The record its last commit replaced, where that one placed, claimed
    /// and parked nothing ([`RunRecord::may_stand_again`]): a run woken
    /// for a read that moved finds it standing again where every read of
    /// it gives what it gave (`Ctx::last_run_stands`), a value that moved
    /// and moved back (a citation's first pass and its last, the font the
    /// pass between loaded first).
    pub(crate) prior: Mx<Option<Arc<RunRecord>>>,
    /// What an idle worker made of its next run while it was held
    /// ([`Trial`]).
    pub(crate) trial: Mx<Trial>,
    /// Counts its wakes (`sched::merge_woke`): a trial that went on from a
    /// state of its last run chose where by the wake it had.
    pub(crate) wakes: AtomicU32,
    /// The fields its predictions were filed for at its placement, and
    /// their relations (`commit::file_predicted`), not walked yet: the
    /// walk its placer owes the readers after it (`settle_predictions`),
    /// whatever the node's own run did meanwhile. A run that commits
    /// before that walk confirms the predictions, changes nothing and
    /// walks nothing, and a walk that looked for a provisional record
    /// found it run and went nowhere: floats2col at -j16, a page's
    /// finisher placed with its `\@currlist` predicted empty ran and
    /// committed between its placement and its placer's walk, and the
    /// float's append after it kept the list its definer before it gave,
    /// "Float(s) lost" (#40).
    pub(crate) owed: Mx<Vec<(Field, Option<Rel>)>>,
    /// Who woke it last and why: the realised chain.
    pub(crate) woke: Mx<Option<Wake>>,
    /// A re-ask that came while it ran (`sched::mark_stale` leaves a
    /// running node to its commit): the wake, for the run's next check
    /// (`Ctx::tick`) to stop it on if one of its reads moved; the flag
    /// says one waits, read without the lock.
    pub(crate) stale_wake: Mx<Option<Wake>>,
    pub(crate) stale: AtomicBool,
    /// The first commit whose filed readers stand
    /// ([`crate::commit::FILED`], [`ReadRec::filed`]): every commit after it
    /// went on from the run before and kept its reads.
    pub(crate) filed_floor: AtomicU32,
    /// A re-ask came while this run ran. Unlike [`Node::stale`] it stays
    /// set to the commit: what the commit does not check of itself, the
    /// filed reads, it checks when this says one may have moved.
    pub(crate) asked: AtomicBool,
    /// A placement's commit owed it a re-ask while another placement it
    /// reads was still to run (`commit::ask_placer`): asked once the last
    /// of them commits, so it takes all their outputs in one run.
    pub(crate) owed_ask: AtomicBool,
    /// Its commits as a sequence a placer looks at (`Ctx::placed_keys_built`,
    /// the check of a placement waited for in `commit::commit`): odd from
    /// the publication of a commit's record, before the commit reads its
    /// parent's record, to the end of that run (`sched`'s `end_run`, its
    /// state left `Running`), even otherwise. One that had not moved past
    /// a placer's look by the time the placer published its record makes
    /// its next commit read that record.
    pub(crate) commit_seq: AtomicU32,
    /// Its wake is more than one: a re-ask came while it was queued (or a
    /// re-ask kept for a run's check while one was) and only one cause is
    /// told ([`crate::sched`]'s `merge_woke`, `note_stale`). The next run
    /// takes it (`Ctx::new`): woken by the answer it parked on, it is not
    /// woken by that answer alone, and its commit checks the reads it kept.
    pub(crate) woke_merged: AtomicBool,
    /// Fields whose walks stopped at it while it had not committed
    /// (`commit::first_hole`), each with the scope depth of the definition
    /// walked from: walked on from it when it commits, is taken or is
    /// removed.
    pub(crate) stopped: Mx<Stopped>,
    /// Runs that met it as the first node before them that has not
    /// committed (`Ctx::hole_before`), with their serial then: asked
    /// again when it commits, is taken, is removed or moves.
    pub(crate) waiters: Mx<Vec<(NodeId, u32)>>,
    /// Runs that read their siblings (`Ctx::following`) over it, with their
    /// serial then: each change of it as one (taken, given back, removed,
    /// its text replaced, a node put after it) checks their answers, and
    /// asks again those that moved (`commit::check_pullers`).
    pub(crate) pullers: Mx<Vec<(NodeId, u32)>>,
    /// Range readers whose range starts or ends at it: asked again when
    /// it is removed (their bound gone, they answer none).
    pub(crate) bounded: Mx<Vec<(Field, RangeKey, RangeReader)>>,
    /// Nanoseconds of its last run, its commit and its walk forward, and
    /// when it committed (from the evaluation's start).
    pub(crate) run_ns: AtomicU64,
    pub(crate) commit_ns: AtomicU64,
    pub(crate) reask_ns: AtomicU64,
    pub(crate) done_ns: AtomicU64,
    /// Reruns caused by `At::Final` re-asks in this evaluation
    /// (`Limits::final_reruns`), and the build they count in (`Engine::final_gen`); past
    /// the limit the node is capped.
    pub(crate) final_reruns: AtomicU32,
    pub(crate) final_epoch: AtomicU64,
    /// Runs wait for this node's commit (`Shared::waiting` has an entry
    /// for it): set under that lock by the run that parks, cleared under
    /// it by the commit that releases them; a commit that finds it unset
    /// takes no lock (`sched::release_waiting`).
    pub(crate) awaited: AtomicBool,
    /// Its placer stopped for its output (`Ctx::ask_placed`) and it has not
    /// committed since.
    pub(crate) wanted: AtomicBool,
    /// A run gave its worker to this node (`Ctx::yield_to_prefix`) and
    /// waits in `Shared::yielders` under its id: queued again once this
    /// node is taken to run (`sched::release_yielders`), not only at its
    /// commit. Set under that lock by the run that yields.
    pub(crate) yielded_to: AtomicBool,
    /// The node whose claim took it (raw id + 1; 0: none), set and
    /// cleared under its segment's write lock (`commit::apply_claim`): a
    /// claim passes over a sibling another claimer holds, and gives back
    /// only its own.
    pub(crate) claimer: AtomicU64,
    /// The furthest sibling its claim holds (raw id + 1; 0: none): a
    /// claim made smaller gives back what it holds up to there, past
    /// siblings it never held.
    pub(crate) claim_end: AtomicU64,
    /// Held over one claim's walk of its siblings (`commit::apply_claim`:
    /// `claim_end` read, the siblings taken or given back, `claim_end`
    /// stored): two walks of one claimer (its run's claim, its commit's,
    /// the give-back when it is taken or removed) interleaved, the later
    /// store left `claim_end` short of a sibling the other took, which no
    /// give-back reached again. True once it leaves the line
    /// (`commit::release_leaving`): from then on it claims nothing.
    pub(crate) claim_mx: Mx<bool>,
    /// A run of it stopped at the settling layer's frontier
    /// (`Ctx::hold_at_frontier`, `Ctx::wait_settled`): one begun past the
    /// frontier would most likely stop there again, its work thrown away,
    /// so it waits for the frontier first (`sched::work`). Only when it
    /// runs: what it makes is what it would make anyway.
    pub(crate) held_frontier: AtomicBool,
    /// Its last run's distance past the frontier where it read, in places
    /// plus one (0: not past it): a refutation of that run halves the
    /// speculation window (docs/spec-window.md).
    pub(crate) ahead: std::sync::atomic::AtomicU64,
    /// Its run was held by the window alone, not a read of the layer's
    /// (`Ctx::hold_at_frontier`): it waits for the window, not the
    /// frontier (`sched::frontier_holds`).
    pub(crate) held_window: AtomicBool,
    /// Let go from a hold of the window's (`sched::release_frontier`):
    /// its next run is not held by the window again, whatever the width
    /// is when it starts (docs/spec-window.md, Progress: a release is a
    /// run, never a hold again).
    pub(crate) window_pass: AtomicBool,
    /// Let go past the settling layer's frontier with nothing else to run
    /// (`Pool::release_past_only`): its next run's reads of the layer's
    /// fields are not held at the frontier, which stays where the layer
    /// set it.
    pub(crate) frontier_pass: AtomicBool,
    /// The evaluation (`run_epoch`) and pass of the loop-back it was last let
    /// run past the frontier in, on what the pass before left there, and how
    /// often (`sched::on_last_pass`).
    pub(crate) ahead_pass: AtomicU64,
    /// The evaluation (`run_epoch`) a guess it went on was wrong in
    /// (`Ctx::guess_missed`).
    pub(crate) guess_missed: AtomicU64,
    /// Its last run stopped until the frontier passes it, whatever else
    /// there is to run (`Ctx::wait_settled`): no pass lets it go.
    pub(crate) held_settled: AtomicBool,
    /// The fields a commit of a run re-asked while it ran changed but did
    /// not walk (`commit::commit`): the node runs again at once, and its
    /// next commit, of whatever kind, or its removal walks them
    /// (`commit::flush_unwalked`), against what each reader read.
    pub(crate) unwalked: Mx<Vec<Field>>,
    /// The definitions it had filed in a wider scope than the one that took
    /// its place, or that went, by the depth they were filed at, until the
    /// walk of their field goes (`commit::reask`): as far as the wider was
    /// seen.
    pub(crate) widened: Mx<Vec<(Field, u16)>>,
    /// The fields a walk under way goes from the node's label for (a
    /// commit's after its lock, `commit::flush_unwalked`'s), each with that
    /// walk's token (`commit::Walking`), dropped once it is done. A
    /// relocation lifting the node meanwhile walks them from the label it
    /// leaves (`commit::lift`): the walk itself starts where the node
    /// stands when it goes.
    pub(crate) walking: Mx<Vec<(Field, u64)>>,
    /// `unwalked` is not empty: what the node has filed is its stale
    /// run's, and its next commit is coming (`Ctx::wait_for_settling`).
    pub(crate) transient: AtomicBool,
    /// The wave (`Engine::quiets`) the run its last commit made began in,
    /// and its run under way's: a settling node's re-ask of a reader is
    /// the layer's feedback, held to the quiet point, only from a later
    /// wave than the reader's read (`sched::same_wave`).
    pub(crate) run_start: AtomicU64,
    pub(crate) run_began: AtomicU64,
    /// (`PHITEX_RUNCOST`, profile) Its last finished run's cost: operation
    /// and `[cpu ns, cycles, instructions, cache refs, cache misses, lock
    /// wait ns, reads, wall ns, runs]`, summed over the kept runs at the
    /// evaluation's end (`obs::runcost_report`).
    #[cfg(feature = "profile")]
    pub(crate) cost: crate::lock::Mx<Option<(&'static str, [u64; 9])>>,
    /// The run its last commit made, and its run under way, were asked
    /// for by another node's commit in their wave (a re-ask, a
    /// placement), not by an edit: a link of a chain of re-asks, whose
    /// own re-asks are not held (`sched::same_wave`).
    pub(crate) run_chained: AtomicBool,
    pub(crate) chain_began: AtomicBool,
    /// Its runs ahead of the frontier refuted by the page layer
    /// (`commit::reask_reader`; `PHITEX_WINDOW_WAVE`).
    pub(crate) layer_refuted: AtomicU32,
    /// A wake of it moved the settling layer's frontier back
    /// (`sched::frontier_back`): the frontier it set, the one it replaced
    /// and `Engine::frontier_gen` then. Its commit puts the replaced one
    /// back when nothing has set the frontier since and the layer is not
    /// to run again (`sched::frontier_restore`).
    pub(crate) back_frontier: Mx<Option<(u64, u64, u64)>>,
    /// Its re-asks for fields changed by commits still going on: the
    /// committing node, that commit's run serial, the node's `restated`
    /// then and the field (`sched::asked_before`).
    pub(crate) asks: Mx<Vec<(NodeId, u32, u32, Field)>>,
    /// Counts the times what it filed changed other than by a commit's
    /// filing of its run: a value put right in place (a relation counted
    /// again from its input, `commit::settle_rel`, `commit::walk_here`),
    /// its brackets filed (`commit::file_brackets`, by its commit or a
    /// claim's), its products taken back (`commit::retract_products`). A
    /// re-ask for a change made before carried the older state
    /// (`sched::asked_before`).
    pub(crate) restated: AtomicU32,
    /// Counts its commits, a run's and a stand's (`commit::commit_stood`,
    /// which keeps the record and its serial): the commit a re-ask came
    /// from (`sched::asked_before`).
    pub(crate) commits: AtomicU32,
    /// Placed as its placer's continuation (`Ctx::follow`,
    /// `Ctx::follow_after`), not as its child: a node placed after the
    /// placer and its children goes before it.
    pub(crate) follows: AtomicBool,
    /// The node it was placed right after (raw id + 1; 0: pushed by the
    /// client, after none): the `at` of a `Ctx::follow_after`, else the
    /// placer or the placement before it. A placement kept where it stood
    /// is checked against it (`commit::stranded`).
    pub(crate) anchor: AtomicU64,
    /// Its parked state (`Ctx::park`) rests on a read that moved: a run
    /// that went on from it read one kept from the run before that no
    /// longer holds. The next run is offered none (`Ctx::resumed`).
    pub(crate) state_stale: AtomicBool,
    /// Its last commit's definitions are none of a settling layer's
    /// decisions (`Ctx::settle_now`): a reader outside the layer is
    /// re-asked at once, not held to the quiet point
    /// (`sched::settles_edge`).
    pub(crate) settle_now: AtomicBool,
    /// Its last run panicked on inputs that hold, held for
    /// `Engine::evaluate`'s decision once the line is quiet: no run of it
    /// comes in this pool, so no run waits for its commit
    /// (`sched::settled_node`).
    pub(crate) held_panic: AtomicBool,
    /// Where it stands among the nodes placed at its anchor: 0 a child
    /// of it, 1 after it and its children (another's `Ctx::follow_after`,
    /// or the placement after it in its placer's run), 2 its own
    /// continuation (`Ctx::follow`). Those of a lower slot stand before
    /// those of a higher one.
    pub(crate) slot: AtomicU8,
    /// Whether its last commit was refuted by the commit itself (a read it
    /// resumed on moved): its record's reads may hold while the state it
    /// parked rests on the old answers (`Ctx::last_run_stands`).
    pub(crate) refuted: AtomicBool,
    /// Its last commit that published anything moved what a later node
    /// read, or it never ran (`sched::note_move`): those wait for it to
    /// settle (`sched::hold_for`). A node of a chain, or one that never ran,
    /// is listed in `Engine::movers`.
    pub(crate) moves: AtomicBool,
    /// A read of a range the last run had an answer to moved since, or one it
    /// kept of the run before it had by its commit: the run that comes is not
    /// woken by the answer it parked on (`RunProduct::on_park`), though it be
    /// of that field.
    pub(crate) kept_moved: AtomicBool,
    /// Its text was replaced, or it was asked to run again, by the client
    /// (`Engine::replace`, `Engine::refresh_where`) and it has not
    /// committed since: what it defines now is not known, so a reader its
    /// last commit's definitions reached waits for it (`sched::hold_for`),
    /// whatever order the last evaluation's commits came in. Cleared by
    /// its next commit.
    pub(crate) edited: AtomicBool,
    /// It is the front of a node an edit removed (`sched::mark_front`):
    /// the first after it to run again, those after it waiting for it
    /// in `Engine::movers` until it commits (`sched::clear_front`).
    pub(crate) front: AtomicBool,
    /// It was stopped before a run to wait for a node (`sched::work`): the
    /// wake that asked for the run still stands; its waiting ended by
    /// that node's settling clears this (`sched::release_waiting`), a
    /// quiet point's does not.
    pub(crate) held: AtomicBool,
    /// How long its longest run that committed took, ns (`sched::work`).
    pub(crate) full_ns: AtomicU64,
    /// How long its runs take, for whether one waits for the nodes before
    /// it (`sched::LONG_RUN_NS`, [`Node::long_ns`]): what evaluation
    /// `long_epoch`, the last it ran in, began with, and its longest run
    /// that committed in it.
    pub(crate) long: AtomicU64,
    pub(crate) longest: AtomicU64,
    pub(crate) long_epoch: AtomicU64,
    /// Its order among the nodes placed after the same anchor in slot 1
    /// by different placers (`Ctx::rank_placement`): one of a lower rank
    /// stands before one of a higher; 0 none (placed right after the
    /// anchor's children, before those already there).
    pub(crate) rank: AtomicU64,
    /// Its operation's static effect (`Operation::effect`), packed
    /// (`pack_effect`): asked once when the node is made or its text
    /// replaced.
    pub(crate) effect: AtomicU32,
    /// It has brackets filed in its segment.
    pub(crate) has_brackets: AtomicBool,
    /// The scope epoch its last change of brackets made
    /// (`Engine::scope_gen`): the walk that re-asks the readers after
    /// that change trusts where depths agree again only if no other
    /// change was filed since (`commit::reask_after_effect_at`).
    pub(crate) bracket_gen: AtomicU64,
    /// The scope count when a walk after a change of its brackets last
    /// began reckoning on them (`commit::reask_after_effect_with`): below
    /// `bracket_gen`, its last change's walk is still to go
    /// (`commit::first_bracket_change_since`).
    pub(crate) bracket_walked: AtomicU64,
    /// The nodes whose reads are anchored at it (`At::Before`,
    /// `At::AfterOwn`), and the witnesses filed at it
    /// ([`crate::guard::Foreign`]): a walk past it asks their records, its
    /// removal or move asks them again. A node each, not a field each: a
    /// picture's run reads 144 000 fields at its parent.
    pub(crate) foreign: Mx<crate::guard::Foreign>,
    /// `foreign` was ever filed into: a walk past a node never read at by
    /// another takes no lock of it for that.
    pub(crate) has_foreign: AtomicBool,
    /// Relocated since its last commit (`commit::relocate`): its next
    /// commit checks its placements where it stands now, though its run
    /// published nothing new (`Ctx::unchanged`).
    pub(crate) moved: AtomicBool,
    /// Times it was taken off its label to stand elsewhere (`commit::lift`):
    /// a place told by it as a neighbour (`commit::Beside`) is where it
    /// stands only while this is the same.
    pub(crate) lifts: AtomicU64,
    /// Its claim takes every node after it in its unit, not its siblings
    /// alone (`Ctx::claim_rest`: the job is over at it); cleared by an
    /// ordinary claim.
    pub(crate) claim_all: AtomicBool,
}

/// An effect as 32 bits: closes, opens, `before`, and whether pending.
pub(crate) fn pack_effect(e: Effect) -> u32 {
    let b = e.brackets();
    u32::from(b.closes)
        | (u32::from(b.opens) << 8)
        | (u32::from(b.before) << 16)
        | (u32::from(e == Effect::Pending) << 17)
}

/// The brackets of a packed effect, and whether it is pending.
pub(crate) fn unpack_effect(x: u32) -> (Brackets, bool) {
    let b = Brackets {
        closes: (x & 0xff) as u8,
        opens: ((x >> 8) & 0xff) as u8,
        before: x & (1 << 16) != 0,
    };
    (b, x & (1 << 17) != 0)
}

impl Node {
    /// A run of `ns` that committed in evaluation `epoch`.
    pub(crate) fn took(&self, ns: u64, epoch: u64) {
        self.full_ns.fetch_max(ns, Ordering::Relaxed);
        if self.long_epoch.load(Ordering::Relaxed) == epoch {
            self.longest.fetch_max(ns, Ordering::Relaxed);
        } else {
            self.long.store(self.long_next(), Ordering::Relaxed);
            self.longest.store(ns, Ordering::Relaxed);
            self.long_epoch.store(epoch, Ordering::Relaxed);
        }
    }

    /// How long its runs take, as evaluation `epoch` counts it: the longest
    /// in it or in the one it last ran in, or half of what that one began
    /// with (a run there may have been a short one on a value on the way).
    /// The clean build's count half: a first run makes what the others find
    /// made. (The longest ever, one clean build's 101 ms decided for good:
    /// sample-sigconf's last page, 89 to 118 ms there and 10 to 18 in an
    /// edit, waited for every node before it in all the sessions on 17 of
    /// 24 graphs, a sentence's edit 75 to 115 ms where the other seven gave
    /// 62 to 66.)
    pub(crate) fn long_ns(&self, epoch: u64) -> u64 {
        if self.long_epoch.load(Ordering::Relaxed) == epoch {
            self.long
                .load(Ordering::Relaxed)
                .max(self.longest.load(Ordering::Relaxed))
        } else {
            self.long_next()
        }
    }

    /// [`Node::long_ns`] in an evaluation after those it ran in: what a
    /// saved graph has of it.
    pub(crate) fn long_next(&self) -> u64 {
        let clean = self.long_epoch.load(Ordering::Relaxed) == 1;
        let x = self.longest.load(Ordering::Relaxed);
        (if clean { x / 2 } else { x }).max(self.long.load(Ordering::Relaxed) / 2)
    }

    pub(crate) fn new(
        id: NodeId,
        unit: UnitId,
        op: OpId,
        args: Vec<ValueId>,
        parent: Option<NodeId>,
        depth: u32,
        seg: SegId,
        pos: Pos,
    ) -> Node {
        Node {
            final_reruns: AtomicU32::new(0),
            final_epoch: AtomicU64::new(0),
            awaited: AtomicBool::new(false),
            wanted: AtomicBool::new(false),
            yielded_to: AtomicBool::new(false),
            claimer: AtomicU64::new(0),
            claim_end: AtomicU64::new(0),
            claim_mx: Mx::new(false),
            held_frontier: AtomicBool::new(false),
            ahead: std::sync::atomic::AtomicU64::new(0),
            held_window: AtomicBool::new(false),
            window_pass: AtomicBool::new(false),
            frontier_pass: AtomicBool::new(false),
            ahead_pass: AtomicU64::new(0),
            guess_missed: AtomicU64::new(0),
            held_settled: AtomicBool::new(false),
            unwalked: Mx::new(Vec::new()),
            widened: Mx::new(Vec::new()),
            walking: Mx::new(Vec::new()),
            transient: AtomicBool::new(false),
            run_start: AtomicU64::new(0),
            run_began: AtomicU64::new(0),
            #[cfg(feature = "profile")]
            cost: crate::lock::Mx::new(None),
            run_chained: AtomicBool::new(false),
            chain_began: AtomicBool::new(false),
            layer_refuted: AtomicU32::new(0),
            back_frontier: Mx::new(None),
            asks: Mx::new(Vec::new()),
            restated: AtomicU32::new(0),
            commits: AtomicU32::new(0),
            follows: AtomicBool::new(false),
            anchor: AtomicU64::new(0),
            state_stale: AtomicBool::new(false),
            settle_now: AtomicBool::new(false),
            held_panic: AtomicBool::new(false),
            slot: AtomicU8::new(0),
            rank: AtomicU64::new(0),
            full_ns: AtomicU64::new(0),
            long: AtomicU64::new(0),
            longest: AtomicU64::new(0),
            long_epoch: AtomicU64::new(u64::MAX),
            refuted: AtomicBool::new(false),
            moves: AtomicBool::new(false),
            kept_moved: AtomicBool::new(false),
            edited: AtomicBool::new(false),
            front: AtomicBool::new(false),
            held: AtomicBool::new(false),
            effect: AtomicU32::new(0),
            has_brackets: AtomicBool::new(false),
            bracket_gen: AtomicU64::new(0),
            bracket_walked: AtomicU64::new(0),
            foreign: Mx::new(crate::guard::Foreign::default()),
            has_foreign: AtomicBool::new(false),
            moved: AtomicBool::new(false),
            lifts: AtomicU64::new(0),
            claim_all: AtomicBool::new(false),
            id,
            unit,
            op: AtomicU32::new(op.0),
            text: Lock::new(args.into()),
            parent,
            depth,
            seg: AtomicU32::new(seg.0),
            pos: AtomicU64::new(pos.0),
            state: AtomicU8::new(State::Dirty as u8),
            committing: AtomicBool::new(false),
            late_stops: AtomicBool::new(false),
            runs: AtomicU32::new(0),
            run_epoch: AtomicU64::new(0),
            reruns: AtomicU32::new(0),
            parked_on: Mx::new(None),
            serial: AtomicU32::new(0),
            last: Mx::new(None),
            prior: Mx::new(None),
            trial: Mx::new(Trial::None),
            wakes: AtomicU32::new(0),
            owed: Mx::new(Vec::new()),
            woke: Mx::new(None),
            stale_wake: Mx::new(None),
            filed_floor: AtomicU32::new(0),
            asked: AtomicBool::new(false),
            owed_ask: AtomicBool::new(false),
            commit_seq: AtomicU32::new(0),
            woke_merged: AtomicBool::new(false),
            stale: AtomicBool::new(false),
            stopped: Mx::new(Stopped::default()),
            waiters: Mx::new(Vec::new()),
            pullers: Mx::new(Vec::new()),
            bounded: Mx::new(Vec::new()),
            run_ns: AtomicU64::new(0),
            commit_ns: AtomicU64::new(0),
            reask_ns: AtomicU64::new(0),
            done_ns: AtomicU64::new(0),
        }
    }

    pub(crate) fn op(&self) -> OpId {
        OpId(self.op.load(Ordering::Acquire))
    }

    pub(crate) fn args(&self) -> Arc<[ValueId]> {
        self.text.read().clone()
    }

    pub(crate) fn state(&self) -> State {
        match self.state.load(Ordering::Acquire) {
            0 => State::Clean,
            1 => State::Dirty,
            2 => State::Running,
            3 => State::RunningDirty,
            4 => State::Inert,
            6 => State::RunningInert,
            _ => State::Gone,
        }
    }

    pub(crate) fn cas_state(&self, from: State, to: State) -> bool {
        let ok = self
            .state
            .compare_exchange(from as u8, to as u8, Ordering::AcqRel, Ordering::Acquire)
            .is_ok();
        if ok && matches!(to, State::Gone | State::Inert | State::RunningInert) {
            self.im_gone(to);
        }
        ok
    }

    pub(crate) fn set_state(&self, s: State) {
        self.state.store(s as u8, Ordering::Release);
        if matches!(s, State::Gone | State::Inert | State::RunningInert) {
            self.im_gone(s);
        }
    }

    /// (`PHITEX_INTERMED_LOG`) The node left the line or was taken by a
    /// claim: its runs are not kept.
    fn im_gone(&self, s: State) {
        if crate::obs::im_on() {
            elog!(
                "img\t{}\t{}\t{s:?}",
                crate::sched::log_clock(std::time::Instant::now()),
                self.id.raw()
            );
        }
    }

    /// The node whose claim holds it.
    pub(crate) fn claimer(&self) -> Option<NodeId> {
        self.claimer
            .load(Ordering::Acquire)
            .checked_sub(1)
            .map(NodeId::from_raw)
    }

    /// Whether a claim of a node before `me` (at `at`) holds it: one
    /// `me` cannot take. A claimer after `me` holds it inside its own
    /// span, which `me` takes with the claimer.
    pub(crate) fn held_before(&self, eng: &crate::engine::Engine, me: NodeId, at: crate::order::Pos) -> bool {
        self.claimer().is_some_and(|c| {
            let cn = eng.node(c);
            c != me && cn.state() != State::Gone && cn.pos_hint() < at
        })
    }

    /// Taken by a claim (`Inert`, or `RunningInert` while a run is in
    /// progress).
    pub(crate) fn taken(&self) -> bool {
        matches!(self.state(), State::Inert | State::RunningInert)
    }

    /// Takes it for a claim: `Inert`, or `RunningInert` while a run of it is
    /// in progress (that run's worker holds its count of the outstanding
    /// nodes). False if it was taken or gone already.
    pub(crate) fn take(&self) -> bool {
        loop {
            let (from, to) = match self.state() {
                s @ (State::Clean | State::Dirty) => (s, State::Inert),
                s @ (State::Running | State::RunningDirty) => (s, State::RunningInert),
                State::Inert | State::RunningInert | State::Gone => return false,
            };
            if self.cas_state(from, to) {
                return true;
            }
        }
    }

    /// Gives it back from a claim: true when it is `Dirty` now and the
    /// caller queues it; a run still in progress is made `RunningDirty`
    /// instead, for its worker to queue once it ends.
    pub(crate) fn release(&self) -> bool {
        loop {
            match self.state() {
                State::Inert => {
                    if self.cas_state(State::Inert, State::Dirty) {
                        return true;
                    }
                }
                State::RunningInert => {
                    if self.cas_state(State::RunningInert, State::RunningDirty) {
                        return false;
                    }
                }
                State::Clean | State::Dirty | State::Running | State::RunningDirty | State::Gone => return false,
            }
        }
    }

    pub(crate) fn seg_hint(&self) -> SegId {
        SegId(self.seg.load(Ordering::Acquire))
    }

    /// The node it was placed right after (none: pushed by the client).
    pub(crate) fn anchor(&self) -> Option<NodeId> {
        match self.anchor.load(Ordering::Acquire) {
            0 => None,
            a => Some(NodeId::from_raw(a - 1)),
        }
    }

    pub(crate) fn slot(&self) -> u8 {
        self.slot.load(Ordering::Acquire)
    }

    pub(crate) fn rank(&self) -> u64 {
        self.rank.load(Ordering::Acquire)
    }

    pub(crate) fn pos_hint(&self) -> Pos {
        Pos(self.pos.load(Ordering::Acquire))
    }

    /// Whether a run of it has committed.
    pub(crate) fn committed(&self) -> bool {
        self.serial.load(Ordering::Acquire) > 0
    }

    /// Never committed and not taken or removed: its contributions are
    /// still to come.
    /// To run, again or for the first time (a hole, or a node refuted
    /// since its last commit), or running short of its commit's filing
    /// (`committing`, set under the segment's lock the commit takes the
    /// `next` readers stopped at it under): what it contributes is not
    /// known.
    pub(crate) fn is_open(&self) -> bool {
        match self.state() {
            State::Dirty => true,
            State::Running | State::RunningDirty => self.is_hole() || !self.committing.load(Ordering::Acquire),
            _ => false,
        }
    }

    pub(crate) fn is_hole(&self) -> bool {
        !self.committed() && matches!(self.state(), State::Dirty | State::Running | State::RunningDirty)
    }

    /// A hole a run may wait for: one whose commit can come in this pool.
    /// Not a node whose run panicked on inputs that hold (held for the
    /// evaluation's decision, `held_panic`): no commit of it comes, and
    /// `sched::park_waiting` takes it as settled, queueing the waiter
    /// again at once, so a search that named it named it again on every
    /// run (kotex-utf at -j4: three readers ran a million times each,
    /// waiting for the held 1825). Every wait's search of the holes before
    /// a reader asks this one predicate; for a hole it is exactly
    /// `!sched::settled_node`.
    pub(crate) fn awaitable(&self) -> bool {
        self.is_hole() && !self.held_panic.load(Ordering::Acquire)
    }

    pub(crate) fn record(&self) -> Option<Arc<RunRecord>> {
        self.last.lock().clone()
    }

    /// Its last run's record, not a prediction.
    pub(crate) fn run_record(&self) -> Option<Arc<RunRecord>> {
        self.record().filter(|r| !r.provisional)
    }
}

/// A check of a record's reads ([`RunRecord::read_holds`]): the folds
/// it made, and the reads it found holding.
#[derive(Default)]
pub(crate) struct HoldMemo {
    pub(crate) fold: crate::read::FoldMemo,
    held: crate::FxHashMap<((ReadKind, PathId), Option<ValueId>), ()>,
}

/// What a run produced, as the commit took it.
pub(crate) struct RunRecord {
    pub(crate) serial: u32,
    pub(crate) output: ValueId,
    pub(crate) defs: Vec<DefRec>,
    pub(crate) contribs: Vec<(Field, ValueId)>,
    pub(crate) reads: crate::reads::Reads,
    /// The nodes whose definitions its reads got, each once (those it
    /// kept from its last run's with them): what its next run waits for
    /// (`read::open_definer_before`). A hint.
    pub(crate) sources: Box<[NodeId]>,
    /// Its placements in order (`Ctx::child`, `Ctx::follow`), matched by
    /// (op, args) at the next commit so unchanged ones are kept.
    pub(crate) placed: Vec<NodeId>,
    pub(crate) claim: usize,
    /// Its claim was of the rest (`Ctx::claim_rest`, `Node::claim_all`):
    /// kept with the count, which means every text node after it then,
    /// not that many siblings.
    pub(crate) claim_all: bool,
    pub(crate) effect: Effect,
    /// Filed before any run: predictions, replaced by the first commit.
    pub(crate) provisional: bool,
    /// What the run stored for its next run (`Ctx::park`): a long loop's
    /// state at the point it stopped, read back by `Ctx::resumed`. Not a
    /// read: no record, no re-ask. A root at a collection.
    pub(crate) state: Option<ValueId>,
    /// The placements (indices into `placed`) whose next commit re-asks
    /// the node, whatever their output (`Ctx::placed_output_wait`). Not
    /// reads: nothing checks them, no run keeps them.
    pub(crate) waits: Box<[usize]>,
    /// The engine's scope generation before its first read (a run that
    /// kept reads of the one before, that one's when older): while it
    /// stands, a read of a field whose change count is the one it read
    /// at gives what it gave ([`RunRecord::read_holds`]).
    pub(crate) scope_gen: u64,
    /// The same for the relocations counted (`Engine::moves_gen`).
    pub(crate) moves_gen: u64,
    /// The operation and arguments its run began with; None for a
    /// prediction. A run is a function of its text and its reads: a
    /// record stands for a run of the same text alone
    /// ([`RunRecord::made_from`]).
    pub(crate) text: Option<(OpId, Arc<[ValueId]>)>,
    /// Its run told the client something outside the engine
    /// (`Ctx::told_outside`): taken again for a later run, it would tell
    /// nothing.
    pub(crate) told: bool,
}

impl RunRecord {
    /// The values it holds, each given to `keep` (a collection's roots,
    /// `Engine::roots`): its output, the state a resumed run goes on from
    /// (`Ctx::park`), its definitions (an append's items with them: what
    /// the value is made from where the list it grows moves), its
    /// contributions, the fields it read and what it saw, and the text it
    /// was made from.
    pub(crate) fn roots(&self, keep: &mut dyn FnMut(ValueId)) {
        keep(self.output);
        self.state.into_iter().for_each(&mut *keep);
        for d in &self.defs {
            keep(d.f.0);
            keep(d.value);
            if let Some(Rel::Append(x)) = d.rel {
                keep(x);
            }
        }
        for &(f, x) in &self.contribs {
            keep(f.0);
            keep(x);
        }
        for rd in self.reads.iter() {
            if let Some(f) = rd.kind().field() {
                keep(f.0);
            }
            rd.seen().into_iter().for_each(&mut *keep);
        }
        if let Some((_, args)) = &self.text {
            args.iter().for_each(|&x| keep(x));
        }
    }

    /// Whether its run began with `text`: one made before an edit of the
    /// node (`Engine::replace`) is not the run of its text now, whatever
    /// its reads give.
    pub(crate) fn made_from(&self, text: &(OpId, Arc<[ValueId]>)) -> bool {
        self.text
            .as_ref()
            .is_some_and(|(op, args)| *op == text.0 && (Arc::ptr_eq(args, &text.1) || **args == *text.1))
    }

    /// Whether this record, replaced by a later commit, may be taken as a
    /// run's again (`Node::prior`): it placed (but nodes that do
    /// nothing unread, `Operation::idle_unread`, whose outputs it did not
    /// read), claimed, parked, waited for
    /// and told the client nothing, and every read of it is of a field,
    /// an environment value or a fold (no placement's output, sibling,
    /// hole or next contribution, which name the structure it stood in).
    pub(crate) fn may_stand_again(&self, eng: &crate::Engine) -> bool {
        !self.provisional
            && !self.told
            && self.state.is_none()
            && self.placed.iter().all(|&c| {
                eng.placed_node(c)
                    .is_some_and(|n| eng.op(n.op()).idle_unread(&n.args(), eng.values()))
            })
            && self.claim == 0
            && !self.claim_all
            && self.waits.is_empty()
            && self.reads.iter().all(|rd| {
                !matches!(
                    rd.kind(),
                    ReadKind::Placed { .. } | ReadKind::Following { .. } | ReadKind::Next { .. } | ReadKind::Hole
                )
            })
    }

    /// Whether its read `rd` still gives what it gave: unchecked where
    /// nothing of its field changed since it read (a read at a place
    /// that stands, its field's change count as it was, no scope moved),
    /// as a commit's check takes its reads (`commit::commit`'s
    /// refutation); else asked (`read::holds`). A picture's child holds up to 144 000 reads:
    /// asked one by one, a check that found them all standing cost
    /// 70-140 ms (Grail, a deleted paragraph: 0.46 s of it).
    pub(crate) fn read_holds(
        &self,
        eng: &crate::Engine,
        me: &Node,
        rd: &ReadRec,
        scope_moved: bool,
        memo: &mut HoldMemo,
    ) -> bool {
        // (a read made again, as one before it found holding: a run asks
        // one thing many times, a `TikZ` picture microtype's font list
        // 20 592 times by 76 paths, each asked again at every check)
        let key = (rd.key(), rd.seen());
        if memo.held.contains_key(&key) {
            return true;
        }
        let ok = self.read_holds_once(eng, me, rd, scope_moved, &mut memo.fold);
        if ok {
            memo.held.insert(key, ());
        }
        ok
    }

    /// [`RunRecord::read_holds`] for one read.
    fn read_holds_once(
        &self,
        eng: &crate::Engine,
        me: &Node,
        rd: &ReadRec,
        scope_moved: bool,
        memo: &mut crate::read::FoldMemo,
    ) -> bool {
        // (a read at a place: at the reader, or before or after a node
        // still there and not moved, whose answer only a change of its
        // field's definitions moves; not a final read, which reads what
        // was published at a quiet point, nor a fold or a search, whose
        // bounds may go with no change of the field: a read before a
        // node removed since answers none)
        let at_place = |n: NodeId| {
            let a = eng.node(n);
            a.state() != State::Gone && !a.moved.load(Ordering::Acquire)
        };
        let placed = match rd.kind() {
            ReadKind::Field { at: Anchor::Me, .. } => at_place(me.id),
            ReadKind::Field {
                at: Anchor::Before(n) | Anchor::AfterOwn(n),
                ..
            } => at_place(me.id) && at_place(*n),
            ReadKind::Env { .. } => true,
            _ => false,
        };
        // (a derived read's answer is that of the field its name gives
        // now, which may be no field it recorded: one that stood where its
        // name moved recorded the old name's, and a change of the new
        // one left both its fields' counts as they were, so it is asked
        // through its path, `read::through_at`)
        if placed
            && !scope_moved
            && rd.epoch != u64::MAX
            && rd.kind().field().is_some_and(|f| eng.field_epoch(f) == rd.epoch)
            && !crate::read::finds_fields(eng, rd.path())
        {
            return true;
        }
        crate::read::holds(eng, me, rd, memo)
    }

    /// Whether the scope generation moved since its reads were made, or a
    /// node was relocated ([`RunRecord::read_holds`]'s `scope_moved`).
    pub(crate) fn scope_moved(&self, eng: &crate::Engine) -> bool {
        (crate::read::scoped(eng) && eng.scope_gen.load(Ordering::Acquire) != self.scope_gen)
            || eng.moves_gen.load(Ordering::Acquire) != self.moves_gen
    }

    pub(crate) fn provisional(defs: Vec<DefRec>) -> RunRecord {
        RunRecord {
            serial: 0,
            output: ValueId::UNIT,
            defs,
            contribs: Vec::new(),
            reads: crate::reads::Reads::default(),
            sources: Box::default(),
            placed: Vec::new(),
            claim: 0,
            claim_all: false,
            state: None,
            effect: Effect::None,
            provisional: true,
            waits: Box::default(),
            scope_gen: 0,
            moves_gen: 0,
            text: None,
            told: false,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct DefRec {
    pub(crate) f: Field,
    pub(crate) loc: Locality,
    /// For a relation (`Ctx::define_rel`): the value computed from the
    /// reaching input at commit time; `rel` is the relation.
    pub(crate) value: ValueId,
    pub(crate) rel: Option<Rel>,
}

/// Where a read looks, relative to the reader.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub(crate) enum Anchor {
    Me,
    Before(NodeId),
    AfterOwn(NodeId),
    End(UnitId),
    /// The last definition on the line (`At::Final`).
    Final,
}

#[derive(Copy, Clone, PartialEq, Eq, Hash, Debug)]
pub(crate) enum ReadKind {
    Field {
        f: Field,
        at: Anchor,
    },
    /// The environment's value, whatever is defined before.
    Env {
        f: Field,
    },
    /// The fold over contributions to `f` after `from` (None: the unit's
    /// start) and before `to` (None: the reader), or up to and with `to`'s
    /// own (`incl`).
    Fold {
        f: Field,
        from: Option<NodeId>,
        to: Option<NodeId>,
        incl: bool,
    },
    /// The first contribution to `f` after `after` (None: the unit's start).
    Next {
        f: Field,
        after: Option<NodeId>,
    },
    /// The output of the reader's `i`-th placement; with `guess`, one
    /// that has not run yet answers what the reader saw (its guess,
    /// `Ctx::placed_output_or`).
    Placed {
        i: usize,
        guess: bool,
    },
    /// The `i`-th claimed sibling's (op, args).
    Following {
        i: usize,
    },
    /// The first node before the reader on the line that has not
    /// committed (`Ctx::hole_before`).
    Hole,
}

/// One read as its run makes it: validated by recomputing its answer and
/// comparing to `seen`. Its kind inline: no read is interned (a table of
/// kinds cost para4000 2% of its instructions at -j1). A run's reads are
/// a vector of these while it runs; its commit codes them into its
/// record's [`crate::reads::Reads`], about 11 bytes a read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ReadRec {
    kind: ReadKind,
    path: PathId,
    /// Its reader stays filed across commits that went on from its run
    /// ([`crate::commit::FILED`]).
    filed: bool,
    /// Its field's change count before it read ([`crate::Engine`]'s
    /// `field_epoch`; `u64::MAX` for a read of none).
    pub(crate) epoch: u64,
    /// What it saw, [`NO_VALUE`] for none.
    seen: u64,
}

/// A read's `seen` when it saw no value: no id has this tag (7).
pub(crate) const NO_VALUE: u64 = u64::MAX;

impl ReadRec {
    pub(crate) fn new(kind: ReadKind, path: PathId, seen: Option<ValueId>, epoch: u64) -> ReadRec {
        ReadRec {
            kind,
            path,
            filed: false,
            epoch,
            seen: seen.map_or(NO_VALUE, ValueId::raw),
        }
    }

    /// From its parts as a record codes them (`seen` raw).
    pub(crate) fn from_parts(kind: ReadKind, path: PathId, filed: bool, epoch: u64, seen: u64) -> ReadRec {
        ReadRec {
            kind,
            path,
            filed,
            epoch,
            seen,
        }
    }

    /// Its kind and path: equal keys, equal reads but for what they saw.
    pub(crate) fn key(&self) -> (ReadKind, PathId) {
        (self.kind, self.path)
    }

    pub(crate) fn kind(&self) -> &ReadKind {
        &self.kind
    }

    pub(crate) fn kind_path(&self) -> (&ReadKind, PathId) {
        (&self.kind, self.path)
    }

    pub(crate) fn path(&self) -> PathId {
        self.path
    }

    pub(crate) fn seen(&self) -> Option<ValueId> {
        (self.seen != NO_VALUE).then(|| ValueId::from_raw(self.seen))
    }

    /// `seen` as its raw word ([`NO_VALUE`] for none).
    pub(crate) fn seen_raw(&self) -> u64 {
        self.seen
    }

    pub(crate) fn filed(&self) -> bool {
        self.filed
    }

    pub(crate) fn set_filed(&mut self, on: bool) {
        self.filed = on;
    }
}

impl ReadKind {
    /// The field it reads, if one.
    pub(crate) fn field(&self) -> Option<Field> {
        match self {
            ReadKind::Field { f, .. } | ReadKind::Env { f } | ReadKind::Fold { f, .. } | ReadKind::Next { f, .. } => {
                Some(*f)
            }
            ReadKind::Placed { .. } | ReadKind::Following { .. } | ReadKind::Hole => None,
        }
    }
}

pub(crate) struct Wake {
    pub(crate) by: Option<NodeId>,
    pub(crate) cause: Cause,
    pub(crate) at_ns: u64,
}

/// A placement a run asks for.
pub(crate) enum Placement {
    /// After the placer, before its continuation and next sibling.
    Child(OpId, Vec<ValueId>),
    /// After the placer and its children.
    Follow(OpId, Vec<ValueId>),
    /// After node `at` (and its placements).
    FollowAfter(NodeId, OpId, Vec<ValueId>),
    /// After the node the placer's `j`-th placement of this run stands
    /// for (and its placements), `j` before this one.
    FollowAfterPlaced(usize, OpId, Vec<ValueId>),
}

impl Placement {
    pub(crate) fn key(&self) -> (OpId, &[ValueId]) {
        match self {
            Placement::Child(op, a)
            | Placement::Follow(op, a)
            | Placement::FollowAfter(_, op, a)
            | Placement::FollowAfterPlaced(_, op, a) => (*op, a),
        }
    }
}

/// A held node's run made ahead of its turn (`sched::Pool::try_held`): on
/// what stood then, by a worker with nothing to run, committed by nobody.
/// The node's own run takes it for its own where every read of it still
/// gives what it gave (`Ctx::trial_stands`), as a run is a function of its
/// reads.
#[derive(Default)]
pub(crate) enum Trial {
    #[default]
    None,
    /// Under way; whether the node's turn came meanwhile: its queue entry
    /// is the trial's to queue when it ends.
    Running(bool),
    Made(Box<Made>),
    /// Not made ahead again: its run waits for the nodes before it to
    /// settle, or claims or tells what only its turn may.
    Never,
}

pub(crate) struct Made {
    pub(crate) product: Product,
    /// [`Node::wakes`] as it began.
    pub(crate) wakes: u32,
    /// How long it ran, ns.
    pub(crate) ns: u64,
}

impl Product {
    /// Whether it can be committed later than its run ended, at its node's
    /// turn ([`Trial`]): it claimed, waited for, parked on and told
    /// nothing, moved no frontier, and is its own, not its last run's kept.
    pub(crate) fn may_wait(&self) -> bool {
        self.claim == 0
            && !self.claim_all
            && self.waits.is_empty()
            && self.parked_on.is_none()
            && self.frontier.is_none()
            && !self.told
            && !self.settle_now
            && !self.unchanged
            && !self.at_hole
    }
}

impl Made {
    /// Every value it holds: roots of a collection, as a record's.
    pub(crate) fn roots(&self, keep: &mut dyn FnMut(ValueId)) {
        let p = &self.product;
        keep(p.output);
        p.state.into_iter().for_each(&mut *keep);
        p.text.1.iter().for_each(|&x| keep(x));
        for d in &p.defs {
            keep(d.f.0);
            keep(d.value);
            if let Some(crate::Rel::Append(x)) = d.rel {
                keep(x);
            }
        }
        for &(f, x) in &p.contribs {
            keep(f.0);
            keep(x);
        }
        for r in &p.reads {
            r.kind().field().into_iter().for_each(|f| keep(f.0));
            r.seen().into_iter().for_each(&mut *keep);
        }
        for x in &p.placements {
            x.key().1.iter().for_each(|&x| keep(x));
        }
    }
}

/// A run's product, handed to the commit.
pub(crate) struct Product {
    pub(crate) output: ValueId,
    pub(crate) defs: Vec<DefRec>,
    pub(crate) contribs: Vec<(Field, ValueId)>,
    pub(crate) reads: Vec<ReadRec>,
    /// The nodes whose definitions the reads got (`RunRecord::sources`).
    pub(crate) sources: Vec<NodeId>,
    pub(crate) placements: Vec<Placement>,
    /// The placements' ranks (`Ctx::rank_placement`), by index; one past
    /// the end is 0.
    pub(crate) ranks: Vec<u64>,
    pub(crate) claim: usize,
    /// The claim is of the rest (`Ctx::claim_rest`).
    pub(crate) claim_all: bool,
    /// What the run set (`Ctx::set_effect`); None: its operation's.
    pub(crate) effect: Option<Effect>,
    /// The brackets placements of an operation whose effect waits for
    /// its run (`Effect::Pending`) are filed with until they run
    /// (`Ctx::predict_placed_effect`), by placement index.
    pub(crate) place_effects: Vec<(usize, Effect)>,
    /// The scope epoch when the run began (`Engine::scope_gen`): a
    /// bracket changed since may have moved any of its reads.
    pub(crate) scope_gen: u64,
    /// The relocations counted when it began (`Engine::moves_gen`).
    pub(crate) moves_gen: u64,
    /// The changes of structure counted when it began
    /// (`Engine::struct_gen`).
    pub(crate) struct_gen: u64,
    /// The run published nothing new (`Ctx::unchanged`): the last
    /// record's definitions, contributions, placements and output stand,
    /// with this run's reads.
    pub(crate) unchanged: bool,
    /// With `unchanged`, the run's own claim stands, not the last
    /// record's (`Ctx::unchanged_unclaimed`).
    pub(crate) own_claim: bool,
    /// The run stopped at a hole with nothing to say (`Ctx::keep_last_at_hole`):
    /// its last run's products stand, but not that run's state, whose
    /// checkpoints count reads of that run, not of this one's record.
    pub(crate) at_hole: bool,
    /// `Ctx::park`: the state the next run resumes from.
    pub(crate) state: Option<ValueId>,
    /// `Ctx::parked_on`: the field whose answer the run stopped for.
    pub(crate) parked_on: Option<Field>,
    /// The run took its last run's state (`Ctx::resumed`): that run's
    /// reads stand with this one's.
    pub(crate) resumed: std::cell::Cell<bool>,
    /// The site the run was woken by (`Ctx::woken_by`: a range's start,
    /// a changed definition's node): a kept read from it that still moved
    /// at the commit is one the run did not read again where it was told
    /// to go back before it.
    pub(crate) woken_at: Option<NodeId>,
    /// The run was woken by the answer its last run parked on
    /// (`Ctx::parked_on`), and by nothing else (`Node::woke_merged`), so
    /// the kept reads it does not check stood until it ran.
    pub(crate) on_park: bool,
    /// `Ctx::settle_now`: its definitions reach readers outside the
    /// settling layer at once.
    pub(crate) settle_now: bool,
    /// `Ctx::placed_output_wait`: the placements whose next commit
    /// re-asks the run, whatever their output.
    pub(crate) waits: Vec<usize>,
    /// The placements' [`Node::commit_seq`] at the run's first look at
    /// them (`Ctx::placed_keys_built`): a placement waited for whose sequence
    /// has moved since may have committed on this node's record before
    /// this run's, and its guess is checked at the commit.
    pub(crate) looked: crate::FxHashMap<NodeId, u32>,
    /// `Ctx::set_frontier`: the settling layer's frontier this run moves
    /// (`Some(None)`: none, every reader free).
    pub(crate) frontier: Option<Option<NodeId>>,
    /// `Ctx::last_run_stands`: the last run's record, every read of which
    /// still holds; nothing ran ([`crate::commit::commit_stood`]).
    pub(crate) stood: Option<Arc<RunRecord>>,
    /// The node's record when the run began: what an `unchanged` run
    /// keeps, and the commit's only if it is the node's record still
    /// ([`crate::commit::commit`]).
    pub(crate) base: Option<Arc<RunRecord>>,
    /// The operation and arguments the run began with: what its record
    /// was made from (`RunRecord::text`).
    pub(crate) text: (OpId, Arc<[ValueId]>),
    /// `Ctx::told_outside`.
    pub(crate) told: bool,
}

/// The fields whose walks stopped at a node ([`Node::stopped`]), in the
/// order they came, each once, with the least scope depth walked from.
#[derive(Default)]
pub(crate) struct Stopped {
    fields: Vec<(Field, u16)>,
    /// Each field's place in `fields`, once they are many: a class's load
    /// defines some 18,000 fields, each filed with the next node, and
    /// looked for in the list one by one they took a fifth of acmart's
    /// preamble.
    at: Option<Box<crate::FxHashMap<Field, usize>>>,
}

/// The fields a list is searched for one by one ([`Stopped`]).
pub(crate) const FEW: usize = 32;

impl Stopped {
    pub(crate) fn add(&mut self, f: Field, level: u16) {
        let i = match &mut self.at {
            Some(m) => *m.entry(f).or_insert(self.fields.len()),
            None => self.fields.iter().position(|x| x.0 == f).unwrap_or(self.fields.len()),
        };
        if let Some(x) = self.fields.get_mut(i) {
            x.1 = x.1.min(level);
            return;
        }
        self.fields.push((f, level));
        if self.at.is_none() && self.fields.len() > FEW {
            self.at = Some(Box::new(
                self.fields.iter().enumerate().map(|(i, x)| (x.0, i)).collect(),
            ));
        }
    }

    /// The fields, taken from the list.
    pub(crate) fn take(&mut self) -> Vec<(Field, u16)> {
        self.at = None;
        std::mem::take(&mut self.fields)
    }

    pub(crate) fn iter(&self) -> std::slice::Iter<'_, (Field, u16)> {
        self.fields.iter()
    }
}
