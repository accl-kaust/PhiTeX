//! Runs answered by a client's own state,
//! nothing of them committed (docs/spec-skeleton.md part A): the skeleton
//! runs a document's pieces in text order, each on the definitions the
//! skeleton's runs before it made, and predicts what the later pieces
//! read at their start. What a run reads that no earlier one of them
//! defined is answered as it stands before `base`, the first node of the
//! stretch.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::api::{Brackets, Locality, NodeId, OpId, PathId, Rel};
use crate::engine::Engine;
use crate::node::{Anchor, ReadKind, State};
use crate::read::{Reaching, reaching_at};
use crate::values::{Field, ValueId};

/// The client's state: what its runs so far define.
pub trait Lookup {
    /// `Some(x)`: the field as they leave it; `None`: they define none.
    fn get(&self, f: Field) -> Option<Option<ValueId>>;
    /// The scopes they leave open past `base`.
    fn depth(&self) -> u32;
}

struct On {
    base: NodeId,
    look: Rc<dyn Lookup>,
}

thread_local! {
    static ON: RefCell<Option<On>> = const { RefCell::new(None) };
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
}

/// A run answered by a client's state is on this thread.
#[inline]
pub(crate) fn active() -> bool {
    ACTIVE.get()
}

/// None is on this thread any more (one ended by a panic).
pub(crate) fn off() {
    ACTIVE.set(false);
    ON.set(None);
}

/// The answer of [`reaching_at`] in such a run.
#[cold]
pub(crate) fn answer(eng: &Engine, f: Field) -> Option<Reaching> {
    let (base, x) = ON.with_borrow(|o| o.as_ref().map(|o| (o.base, o.look.get(f))))?;
    if let Some(value) = x {
        return Some(Reaching {
            value,
            by: None,
            provisional: false,
        });
    }
    ACTIVE.set(false);
    let r = reaching_at(eng, f, base, false);
    ACTIVE.set(true);
    r.map(|r| Reaching {
        value: r.value,
        by: None,
        provisional: false,
    })
}

/// The scope depth such a run stands at.
pub(crate) fn depth(eng: &Engine) -> Option<u32> {
    ON.with_borrow(|o| {
        let o = o.as_ref()?;
        Some(crate::read::depth_of(eng, o.base).unwrap_or(0) + o.look.depth())
    })
}

/// A definition of a run.
#[derive(Clone, Copy, Debug)]
pub struct Def {
    pub f: Field,
    /// As the client's state has it after the run (a relation's value
    /// computed from the state, an alias followed).
    pub value: ValueId,
    pub loc: Locality,
}

/// What a run made.
#[derive(Clone, Debug, Default)]
pub struct Out {
    /// It ended (no stop, no panic).
    pub ok: bool,
    pub defs: Vec<Def>,
    pub brackets: Brackets,
    /// The nodes it places, in order.
    pub placed: Vec<(OpId, Vec<ValueId>)>,
    pub contribs: Vec<(Field, ValueId)>,
    pub claim: usize,
    pub claim_all: bool,
    pub ns: u64,
    pub stop: String,
}

/// A read a node's record holds.
#[derive(Clone, Copy, Debug)]
pub struct Read {
    pub f: Field,
    pub path: PathId,
    pub seen: Option<ValueId>,
    /// Its aliases followed.
    pub plain: Option<ValueId>,
    /// The field as it stands there, aliases followed, no path applied.
    pub whole: Option<ValueId>,
    /// Looked for at the node's own place (else before another node, or
    /// at an end).
    pub here: bool,
    /// The definer of the answer as it stands.
    pub by: Option<NodeId>,
}

impl Engine {
    /// `f` with every run on this thread answered by `look`, else as the
    /// fields stand before `base`.
    pub fn skel_with<T>(&self, base: NodeId, look: Rc<dyn Lookup>, f: impl FnOnce() -> T) -> T {
        ON.set(Some(On { base, look }));
        ACTIVE.set(true);
        let x = f();
        ACTIVE.set(false);
        ON.set(None);
        x
    }

    /// Node `n` run on the state [`Engine::skel_with`] gives, nothing of it
    /// committed.
    pub fn skel_run(&self, n: NodeId) -> Out {
        let mut out = Out::default();
        let node = self.node(n);
        let op = self.op(node.op()).clone();
        let t0 = std::time::Instant::now();
        let mut cx = crate::ctx::Ctx::new(self, None, node);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| op.run(&mut cx)));
        match r {
            Ok(Ok(x)) => {
                let p = cx.into_product(x);
                out.ok = true;
                out.brackets = p
                    .effect
                    .unwrap_or_else(|| op.effect(&node.args(), self.values()))
                    .brackets();
                out.claim = p.claim;
                out.claim_all = p.claim_all;
                out.placed = p.placements.iter().map(|p| (p.key().0, p.key().1.to_vec())).collect();
                out.contribs = p.contribs;
                out.defs = crate::commit::dedup_defs(p.defs)
                    .into_iter()
                    .map(|d| {
                        let value = match d.rel {
                            None => d.value,
                            Some(r) => self.skel_rel(d.f, r),
                        };
                        Def {
                            f: d.f,
                            value: self.skel_plain(Some(value)).unwrap_or(value),
                            loc: d.loc,
                        }
                    })
                    .collect();
            }
            Ok(Err(_)) => {
                out.stop = format!(
                    "stop:{}:{}",
                    cx.wait_why,
                    cx.wait_on.map_or(-1, |n| i64::try_from(n.raw()).unwrap_or(-1))
                );
            }
            Err(_) => out.stop = "panic".into(),
        }
        out.ns = u64::try_from(t0.elapsed().as_nanos()).unwrap_or(u64::MAX);
        out
    }

    /// `f` run in node `n`'s context, its reads answered by the state
    /// [`Engine::skel_with`] gives.
    pub fn skel_ctx<T>(&self, n: NodeId, f: impl FnOnce(&mut crate::ctx::Ctx<'_>) -> T) -> T {
        f(&mut crate::ctx::Ctx::new(self, None, self.node(n)))
    }

    /// Value `x` of a field seen through `p`.
    #[must_use]
    pub fn skel_through(&self, x: Option<ValueId>, p: PathId) -> Option<ValueId> {
        crate::read::through(
            self,
            Reaching {
                value: x,
                by: None,
                provisional: false,
            },
            p,
        )
    }

    fn skel_rel(&self, f: Field, r: Rel) -> ValueId {
        let input = answer(self, f).and_then(|r| r.value);
        crate::read::rel_value(self, f, input, r)
    }

    /// `x` with its aliases followed on the state given.
    #[must_use]
    pub fn skel_plain(&self, x: Option<ValueId>) -> Option<ValueId> {
        crate::read::through_aliases(self, x)
    }

    /// What a read of `f` through `p` gets on the state given.
    #[must_use]
    pub fn skel_answer(&self, f: Field, p: PathId) -> Option<ValueId> {
        let r = answer(self, f)?;
        crate::read::through(self, r, p)
    }

    /// The reads of fields in node `n`'s last committed run, each once.
    #[must_use]
    pub fn skel_reads(&self, n: NodeId) -> Vec<Read> {
        let node = self.node(n);
        let Some(rec) = node.run_record() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for r in rec.reads.iter() {
            let ReadKind::Field { f, at } = *r.kind() else {
                continue;
            };
            let (here, by) = match at {
                Anchor::Me => (true, reaching_at(self, f, n, false)),
                Anchor::Before(a) => (a == n, reaching_at(self, f, a, false)),
                Anchor::AfterOwn(a) => (false, reaching_at(self, f, a, true)),
                Anchor::End(_) | Anchor::Final => (false, None),
            };
            let whole = crate::read::through_aliases(self, by.and_then(|b| b.value));
            out.push(Read {
                f,
                whole,
                path: r.path(),
                seen: r.seen(),
                plain: crate::read::through_aliases(self, r.seen()),
                here,
                by: by.and_then(|b| b.by),
            });
        }
        out
    }

    /// Node `n`'s last committed run: its definitions as filed and its
    /// brackets.
    #[must_use]
    pub fn skel_record(&self, n: NodeId) -> Option<Out> {
        let rec = self.node(n).run_record()?;
        Some(Out {
            ok: true,
            defs: rec
                .defs
                .iter()
                .map(|d| Def {
                    f: d.f,
                    value: d.value,
                    loc: d.loc,
                })
                .collect(),
            brackets: rec.effect.brackets(),
            placed: rec
                .placed
                .iter()
                .map(|&c| (self.node(c).op(), self.node(c).args().to_vec()))
                .collect(),
            contribs: rec.contribs.clone(),
            claim: rec.claim,
            claim_all: rec.claim_all,
            ns: self.node(n).full_ns.load(std::sync::atomic::Ordering::Relaxed),
            stop: String::new(),
        })
    }

    /// The scopes open where node `n` stands.
    #[must_use]
    pub fn skel_depth(&self, n: NodeId) -> Option<u32> {
        crate::read::depth_of(self, n)
    }

    /// Whether node `n` is on the line with a run of its own, claimed by
    /// none.
    #[must_use]
    pub fn skel_live(&self, n: NodeId) -> bool {
        let x = self.node(n);
        !matches!(x.state(), State::Gone | State::Inert | State::RunningInert) && x.run_record().is_some()
    }

    /// The units, in order.
    #[must_use]
    pub fn skel_units(&self) -> Vec<crate::api::UnitId> {
        (0..self.units.len())
            .map(|u| crate::api::UnitId(u32::try_from(u).unwrap_or(0)))
            .collect()
    }
}
