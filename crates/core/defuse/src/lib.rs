//! The engine: a mergeless, parallel, incremental def-use evaluator.
//!
//! # The picture
//! A document is one line of nodes. Each node is a pure function of what it
//! reads: the definitions of fields reaching its position, the contributions
//! made before it, the environment. It defines fields, contributes to
//! sequences, places children and continuations after itself, and outputs a
//! value. Nothing here knows what a node computes.
//!
//! A read of field `f` at position `p` gives the reaching definition: the last
//! definition of `f` before `p`, or the environment's value. A definition
//! landing at `q` re-asks only the readers of `f` between `q` and the next
//! definition of `f`. Every node runs at once on what it can read now, records
//! what it saw, and is final when what it saw still reaches it. Nothing waits
//! for anything: there is no wait, hold, park, careful mode, round or step.
//!
//! # The structure (what makes it mergeless)
//! There is no world. The line is cut into segments, bounded ranges of
//! positions ([`order`], [`segment`]). A segment owns its nodes, its
//! definitions, the fields read at its nodes, its contributions and their
//! fold; a node's reads are in its record alone, and a walk finds the
//! readers of a field in the records of the nodes it passes ([`guard`],
//! [`reads`]). A commit locks
//! the committing node's own segment and nothing else ([`commit`]); the walk
//! forward that re-asks readers takes read locks of later segments one at a
//! time and flips atomics on nodes. A per-field index ([`index`]) names the
//! segments defining each field, so neither a read nor a commit visits a
//! segment that has nothing of its field. Workers own deques and steal
//! ([`sched`]); there is no central queue, no step, no round, no barrier, no
//! merge and no rebase.
//!
//! # The serial truths, handled without waiting
//! A definition that is "what reached me, plus c" ([`Ctx::define_rel`]) is
//! kept as a relation and recomputed in place when its input changes, without
//! running its node; and once an operation has made such a definition, every
//! pending node of that operation is given the same relation ahead of its run
//! ([`commit::learn_shape`]), so a chain of a thousand counters costs a
//! thousand additions and its readers run side by side. A fold over
//! contributions ([`Ctx::fold`]) is a monoid over per-segment sums, so a step
//! of a page-like fold is logarithmic in the document.
//!
//! # Scopes and loop-back, with the same rules
//! A node may close scopes before itself and open scopes after itself
//! (`Effect`: from its operation when it is made, or from its run). A
//! definition is filed with its scope (`Locality`) and reaches a later
//! position only while that scope is still open there: a read passes over
//! a definition whose scope has closed, to the one before (`read`, with
//! the scopes open at each segment's start cached). A bracket that changes
//! re-asks the readers after it whose answer moved, as a definition does.
//! A loop-back read (`At::Final`) asks for the last definition on the
//! line as it stood when the line was last quiet (nothing queued or
//! running): every such value is published again at each quiet point,
//! and the readers whose answer moved run again, a pass of the loop that
//! reads one whole state of what the pass before wrote, never a part of
//! what the pass is writing. One that never settles is capped
//! (`Limits::final_reruns`, `Report::capped`): no rounds, no declarations.
//!
//! # Rules
//! No TeX name, type or rule enters this crate. No lock is held across a run
//! of an operation or across two segments. Every lock in the crate is listed
//! at the top of [`lock`]; a new one needs a row there.

#![deny(unsafe_code)]
#![allow(clippy::many_single_char_names, clippy::too_many_lines, clippy::too_many_arguments)]

/// (profile) A diagnostic line, buffered per thread (`obs::log_line`).
macro_rules! elog {
    ($($t:tt)*) => {
        crate::obs::log_line(format_args!($($t)*))
    };
}

mod api;
mod commit;
mod crew;
mod ctx;
mod engine;
mod guard;
mod guide;
mod index;
mod lock;
mod memo;
mod node;
pub mod obs;
mod order;
mod persist;
mod persist_probe;
mod read;
mod reads;
mod sched;
mod segment;
pub mod skel;
mod start;
mod table;
mod values;

pub use api::{
    AppendFn, At, Brackets, Cause, EditSource, Effect, EnvProvider, EvalError, FieldAt, Limits, Locality, MayDefine,
    Monoid, NoEdits, NodeId, NodeInfo, NodeState, OpId, Operation, PathId, ProjId, Projection, Rel, Report, Seed,
    SeedProvider, SeqMonoid, Settled, Step, Stop, SumMonoid, Times, UnitId,
};
pub use ctx::{Ctx, View};
pub use engine::{Engine, MoveHook};
pub use lock::held as locks_held;
pub use memo::{StepCode, Trace, TraceRead};
pub use persist::{Export, ImportError, ImportStats, Imported, ReadCheck};
pub use persist_probe::PersistProbe;
pub use read::{alias_of, alias_parts, alias_target_plus, alias_value, alias_value_plus};

/// The stack of every thread a run is made on (the evaluation's own and
/// the pool's): runs nest as deep as their client allows, and TeX allows
/// 10000 nested expansions (TeX Live's `expand_depth`), at up to 1024
/// bytes of stack each on the deepest path measured (`\expanded`, accl
/// job 21489; `\number` 336, conditionals 456): 10 MB, with room for
/// the run below them.
pub const WORKER_STACK: usize = 16 << 20;

/// The engine's threads, kept for the life of the process (an
/// evaluation's own and its pool's), end: each at rest returns now, each
/// working once its job is done, and none is kept again. For a host whose
/// process ends with them (a wasm core's end: its threads are the host's
/// workers); for good.
pub fn end_threads() {
    crew::end();
}

/// The engine's kept threads made now, up to `n` in all, each at rest
/// until a job comes (an evaluation on `n` threads runs on `n` of them):
/// for a host whose threads are slow to start (a wasm core's, each a
/// worker of the host's), which starts them ahead of the first
/// evaluation. None where there are no threads, nor once [`end_threads`]
/// has been called.
pub fn start_threads(n: usize) {
    crew::start(n);
}
pub use guide::{GuideCx, GuideRun, PlaceOf};
pub use start::{Defined, Start, StartProvider};
pub use values::{
    Collected, Field, FxHashMap, FxHashSet, FxHasher, HashBytes, SeqNode, Value, ValueId, Values, hash_bytes,
    hash_words,
};
