//! A node's last run by what it read and left, for a client that keeps
//! it and makes it again in another build (a package load's record,
//! `phitex-tex`'s `pkgrec`): the run is a function of its operation, its
//! arguments and its reads, so where every read gives again what it gave,
//! what it left is what the run would leave.
//!
//! Nothing here runs or commits: [`Engine::run_trace`] reads a record,
//! and a run that makes one again does so through its own [`crate::Ctx`]
//! (its reads, definitions and contributions filed as any run's).

use crate::api::{Effect, Locality, NodeId, PathId, ProjId, Rel, Step};
use crate::engine::Engine;
use crate::node::{Anchor, ReadKind};
use crate::read::SITE;
use crate::values::{Field, ValueId};

/// A read of a [`Trace`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceRead {
    /// The definition of `f` reaching the run, through a path; `by`: a
    /// node's of the line, else the environment's.
    Field {
        f: Field,
        path: PathId,
        seen: Option<ValueId>,
        by: Option<NodeId>,
    },
    /// The environment's value of `f` (`Ctx::env`, `Ctx::env_path`).
    Env {
        f: Field,
        path: PathId,
        seen: Option<ValueId>,
    },
    /// The fold of the contributions to `f` before the run, through a path
    /// (`Ctx::fold_path`; the whole, `Ctx::fold`).
    Before {
        f: Field,
        path: PathId,
        seen: Option<ValueId>,
    },
    /// The last definition of `f` on the line (`At::Final`), through a
    /// path.
    Final {
        f: Field,
        path: PathId,
        seen: Option<ValueId>,
    },
    /// The definition of `f` at the unit's end (`At::End`).
    End { f: Field, seen: Option<ValueId> },
    /// The `i`-th sibling after the run (`Ctx::following`: whole, its
    /// operation, node and arguments), or that none of the text's
    /// operation is there (`Ctx::ends_before`: `ends`).
    Following {
        i: usize,
        ends: bool,
        seen: Option<ValueId>,
    },
    /// A read that names the structure the run stood in (a node it read
    /// at, a placement, a sibling, a hole): no other run can make it.
    /// Its field, and the kind.
    Placed(Option<Field>, &'static str),
}

/// A placement of a [`Trace`].
#[derive(Clone, Debug)]
pub struct Placed {
    /// Its operation, by name.
    pub op: &'static str,
    pub args: Vec<ValueId>,
    /// After the node and its children (`Ctx::follow`), no other place.
    pub follow: bool,
}

/// What a node's last run read and left ([`Engine::run_trace`]).
#[derive(Clone, Debug)]
pub struct Trace {
    pub output: ValueId,
    pub reads: Vec<TraceRead>,
    pub defs: Vec<(Field, Locality, ValueId, Option<Rel>)>,
    pub contribs: Vec<(Field, ValueId)>,
    /// Its placements, in order.
    pub placed: Vec<Placed>,
    pub claim: usize,
    pub claim_all: bool,
    /// The effect its run left (its operation's where the run set none).
    pub effect: Effect,
    /// It parked a state, waits for a placement, or told the client
    /// something outside the engine (`Ctx::told_outside`).
    pub outside: bool,
}

/// A path's step as a code, a number and a value, for a client that
/// writes it down ([`Engine::path_code`], [`Engine::path_of`]).
pub type StepCode = (u8, u64, Option<ValueId>);

impl Engine {
    /// The steps of `p`, coded; none for one that names a place on the
    /// line (the defining node, a path number in a guarded read's spec).
    /// A guarded read's guard (`Step::Member`) is left out: the read
    /// without it depends on more, never on less.
    pub fn path_code(&self, p: PathId) -> Option<Vec<StepCode>> {
        if p == PathId::WHOLE {
            return Some(Vec::new());
        }
        if p == SITE {
            return None;
        }
        let steps = self.path_steps(p)?;
        steps
            .iter()
            .filter(|s| !matches!(s, Step::Member(_)))
            .map(|s| {
                Some(match *s {
                    Step::Index(i) => (0, u64::from(i), None),
                    Step::Last => (1, 0, None),
                    Step::Len => (2, 0, None),
                    Step::Key(x) => (3, 0, Some(x)),
                    Step::Has(x) => (4, 0, Some(x)),
                    Step::Proj(ProjId(i)) => (5, u64::from(i), None),
                    Step::Present => (6, 0, None),
                    Step::Eq(x) => (7, 0, Some(x)),
                    Step::Cmp(x) => (8, 0, Some(x)),
                    Step::Within(x) => (9, 0, Some(x)),
                    Step::Derived(x) => (10, 0, Some(x)),
                    Step::Indices(x) => (11, 0, Some(x)),
                    Step::Keys(x) => (12, 0, Some(x)),
                    Step::Rank(x) => (13, 0, Some(x)),
                    Step::Ranks(x) => (14, 0, Some(x)),
                    Step::Distinct => (15, 0, None),
                    Step::Member(_) | Step::Names(_) | Step::FirstUse(_) | Step::Each(_) => return None,
                })
            })
            .collect()
    }

    /// The path of the steps [`Engine::path_code`] coded.
    pub fn path_of(&self, code: &[StepCode]) -> Option<PathId> {
        if code.is_empty() {
            return Some(PathId::WHOLE);
        }
        let steps: Option<Vec<Step>> = code
            .iter()
            .map(|&(k, n, x)| {
                Some(match (k, x) {
                    (0, _) => Step::Index(u32::try_from(n).ok()?),
                    (1, _) => Step::Last,
                    (2, _) => Step::Len,
                    (3, Some(x)) => Step::Key(x),
                    (4, Some(x)) => Step::Has(x),
                    (5, _) => Step::Proj(ProjId(u16::try_from(n).ok()?)),
                    (6, _) => Step::Present,
                    (7, Some(x)) => Step::Eq(x),
                    (8, Some(x)) => Step::Cmp(x),
                    (9, Some(x)) => Step::Within(x),
                    (10, Some(x)) => Step::Derived(x),
                    (11, Some(x)) => Step::Indices(x),
                    (12, Some(x)) => Step::Keys(x),
                    (13, Some(x)) => Step::Rank(x),
                    (14, Some(x)) => Step::Ranks(x),
                    (15, _) => Step::Distinct,
                    _ => return None,
                })
            })
            .collect();
        Some(self.path(&steps?))
    }

    /// What `n`'s last run read and left; none before its first.
    pub fn run_trace(&self, n: NodeId) -> Option<Trace> {
        let r = self.node(n).run_record()?;
        let reads = r
            .reads
            .iter()
            .map(|rd| {
                let (path, seen) = (rd.path(), rd.seen());
                match *rd.kind() {
                    ReadKind::Field { f, at: Anchor::Me } => TraceRead::Field {
                        f,
                        path,
                        seen,
                        by: self.reaching_def(n, f),
                    },
                    ReadKind::Env { f } => TraceRead::Env { f, path, seen },
                    ReadKind::Fold {
                        f,
                        from: None,
                        to: None,
                        incl: false,
                    } => TraceRead::Before { f, path, seen },
                    ReadKind::Field { f, at: Anchor::Final } => TraceRead::Final { f, path, seen },
                    ReadKind::Field { f, at: Anchor::End(_) } if path == PathId::WHOLE => TraceRead::End { f, seen },
                    ReadKind::Field { f, .. } => TraceRead::Placed(Some(f), "at a node"),
                    ReadKind::Fold { f, .. } => TraceRead::Placed(Some(f), "fold"),
                    ReadKind::Next { f, .. } => TraceRead::Placed(Some(f), "next"),
                    ReadKind::Placed { .. } => TraceRead::Placed(None, "placement"),
                    ReadKind::Following { i } => TraceRead::Following {
                        i,
                        ends: path != PathId::WHOLE,
                        seen,
                    },
                    ReadKind::Hole => TraceRead::Placed(None, "hole"),
                }
            })
            .collect();
        Some(Trace {
            output: r.output,
            reads,
            defs: r.defs.iter().map(|d| (d.f, d.loc, d.value, d.rel)).collect(),
            contribs: r.contribs.clone(),
            placed: r
                .placed
                .iter()
                .map(|&p| {
                    let n = self.node(p);
                    Placed {
                        op: self.node_info(p).map_or("gone", |i| i.op),
                        args: n.args().to_vec(),
                        follow: n.slot() == 2 && n.rank() == 0,
                    }
                })
                .collect(),
            claim: r.claim,
            claim_all: r.claim_all,
            effect: r.effect,
            outside: r.told || r.state.is_some() || !r.waits.is_empty(),
        })
    }
}
