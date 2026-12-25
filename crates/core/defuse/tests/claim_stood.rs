//! A run takes its siblings as it claims them (`Ctx::claim`), before it
//! commits. One stopped after that leaves them held, or given back, with
//! nothing committed; the node's next run may find an earlier record
//! standing (`Ctx::last_run_stands`, `Node::prior`), and what the node
//! holds is that record's claim again. amsldoc's `\hypersetup`, run on a
//! predicted definition, took the text up to the next blank line,
//! `\begin{document}` in it, and was stopped; its record before that
//! stood, and that text was never run: no PDF, 1 clean build in 25 at -j8.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use phitex_defuse::{Ctx, Engine, EvalError, NodeId, NodeState, OpId, Operation, Stop, ValueId};

/// `[x]`: defines `x`.
struct Def;

impl Operation for Def {
    fn name(&self) -> &'static str {
        "def"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let v = cx.values();
        cx.define(v.field("x"), cx.args()[0]);
        Ok(ValueId::UNIT)
    }
}

/// `[]`: reads `x` and claims its next `x % 10` siblings; from 10 on, its
/// run ends there, nothing committed.
struct Claimer(AtomicU64);

impl Operation for Claimer {
    fn name(&self) -> &'static str {
        "claimer"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        self.0.fetch_add(1, Ordering::SeqCst);
        let v = cx.values();
        let x = cx.read(v.field("x"))?.and_then(|x| v.as_int(x)).unwrap_or(0);
        let n = usize::try_from(x % 10).unwrap();
        for i in 0..n {
            let _ = cx.following(i);
        }
        cx.claim(n);
        assert!(x < 10, "ends after its claim");
        Ok(v.int(x))
    }
}

/// `[x]`: outputs x.
struct Text;

impl Operation for Text {
    fn name(&self) -> &'static str {
        "text"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        Ok(cx.args()[0])
    }
}

struct Line {
    e: Engine,
    op: Arc<Claimer>,
    def: OpId,
    d: NodeId,
    c: NodeId,
    texts: Vec<NodeId>,
}

impl Line {
    fn new() -> Line {
        let e = Engine::new();
        let op = Arc::new(Claimer(AtomicU64::new(0)));
        let def = e.register(Arc::new(Def));
        let claimer = e.register(op.clone());
        let text = e.register(Arc::new(Text));
        let u = e.new_unit();
        let d = e.push(u, def, vec![e.values().int(0)]);
        let c = e.push(u, claimer, vec![]);
        let texts = (0..4).map(|i| e.push(u, text, vec![e.values().int(i)])).collect();
        Line {
            e,
            op,
            def,
            d,
            c,
            texts,
        }
    }

    /// `x` set, the line run.
    fn set(&self, x: i64, threads: usize) -> Result<(), EvalError> {
        self.e.replace(self.d, self.def, vec![self.e.values().int(x)]);
        self.e.evaluate(threads).map(|_| ())
    }

    fn runs(&self) -> u64 {
        self.op.0.load(Ordering::SeqCst)
    }

    /// The first `n` texts the claimer's, the others run on their own.
    fn holds(&self, n: usize, what: &str) {
        for (i, &t) in self.texts.iter().enumerate() {
            let s = self.e.node_info(t).unwrap();
            let want = if i < n {
                (NodeState::Inert, Some(self.c))
            } else {
                (NodeState::Done, None)
            };
            assert_eq!((s.state, s.claimer), want, "{what}: text {i}");
        }
        assert!(
            self.e.check_invariants().is_empty(),
            "{what}: {:?}",
            self.e.check_invariants()
        );
    }
}

/// The last run's record stands, after a run stopped past another claim:
/// one of more siblings, then one of fewer.
#[test]
fn a_record_that_stands_holds_what_it_claimed_and_no_more() {
    for threads in [1, 4] {
        for (claimed, stopped) in [(0, 2), (1, 3), (2, 0), (3, 1)] {
            let what = format!("-j{threads}: {claimed} claimed, {stopped} by the run stopped");
            let l = Line::new();
            l.set(claimed, threads).unwrap();
            let n = usize::try_from(claimed).unwrap();
            l.holds(n, &what);
            assert!(matches!(
                l.set(10 + stopped, threads),
                Err(EvalError::OpPanicked { .. })
            ));
            let runs = l.runs();
            l.set(claimed, threads).unwrap();
            assert_eq!(l.runs(), runs, "{what}: its record stands");
            l.holds(n, &what);
        }
    }
}

/// The record before the last stands (`Node::prior`), neither of a claim.
#[test]
fn the_record_before_the_last_holds_what_it_claimed_and_no_more() {
    for threads in [1, 4] {
        let l = Line::new();
        // (another value that claims none)
        l.set(0, threads).unwrap();
        l.set(-10, threads).unwrap();
        assert!(matches!(l.set(12, threads), Err(EvalError::OpPanicked { .. })));
        let runs = l.runs();
        l.set(0, threads).unwrap();
        assert_eq!(l.runs(), runs, "-j{threads}: the record before the last stands");
        l.holds(0, &format!("-j{threads}"));
    }
}
