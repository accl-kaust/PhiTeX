//! A placement whose output its placer does not read has nothing to do
//! (`Ctx::output_wanted`) until a run of the placer stops for it
//! (`Ctx::ask_placed`): then it runs once, on what reaches it, and from
//! then on as any node whose output is read.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};

use phitex_defuse::{Ctx, Engine, Field, OpId, Operation, Stop, ValueId};

#[derive(Default)]
struct Counts {
    /// The child's runs that did its work, and those that did none.
    worked: AtomicU32,
    idle: AtomicU32,
    /// The placer's runs that did the work themselves.
    own: AtomicU32,
}

/// `[f, v]`: defines f = v.
struct Def;

impl Operation for Def {
    fn name(&self) -> &'static str {
        "def"
    }
    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let (f, v) = (Field(cx.args()[0]), cx.args()[1]);
        cx.define(f, v);
        Ok(v)
    }
}

/// `[f]`: twice the value of f, or UNIT where nobody wants it.
struct Kid(Arc<Counts>);

impl Operation for Kid {
    fn name(&self) -> &'static str {
        "kid"
    }
    fn idle_unread(&self, _: &[ValueId], _: &phitex_defuse::Values) -> bool {
        true
    }
    fn runs_before_placer(&self, _: &[ValueId], _: &phitex_defuse::Values) -> bool {
        true
    }
    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        if !cx.output_wanted() {
            self.0.idle.fetch_add(1, SeqCst);
            return Ok(ValueId::UNIT);
        }
        let x = cx.read(Field(cx.args()[0]))?.unwrap_or(ValueId::UNIT);
        self.0.worked.fetch_add(1, SeqCst);
        let v = cx.values();
        Ok(v.int(2 * v.as_int(x).unwrap_or(0)))
    }
}

/// `[f, g]`: g and twice f, the double from its child once it has run
/// before, its own work on its first run.
struct Placer(OpId, Arc<Counts>);

impl Operation for Placer {
    fn name(&self) -> &'static str {
        "placer"
    }
    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let (f, g) = (cx.args()[0], cx.args()[1]);
        let y = cx.read(Field(g))?.unwrap_or(ValueId::UNIT);
        let again = cx.placed_before_ran(self.0, &[f]);
        let i = cx.child_once(self.0, vec![f]);
        let x = if again {
            if cx.placed_output_peek(i) == Some(ValueId::UNIT) || cx.placed_pending(i) {
                return Err(cx.ask_placed(i));
            }
            cx.placed_output_or(i, ValueId::UNIT)
        } else {
            self.1.own.fetch_add(1, SeqCst);
            let x = cx.read(Field(f))?.unwrap_or(ValueId::UNIT);
            let v = cx.values();
            v.int(2 * v.as_int(x).unwrap_or(0))
        };
        Ok(cx.values().list(vec![y, x]))
    }
}

/// A run that placed such a node and did its work itself stands again when
/// its reads come back, as one that placed nothing: a value moved and moved
/// back, and moved again, runs its reader twice in all.
#[test]
fn a_run_whose_placement_nobody_reads_stands_again() {
    let c = Arc::new(Counts::default());
    let e = Engine::new();
    let v = e.values();
    let def = e.register(Arc::new(Def));
    let kid = e.register(Arc::new(Kid(c.clone())));
    let own = e.register(Arc::new(Own(kid, c.clone())));
    let f = v.field("f");
    let u = e.new_unit();
    let d = e.push(u, def, vec![f.0, v.int(1)]);
    let p = e.push(u, own, vec![f.0]);
    e.evaluate(1).unwrap();
    for (k, x) in [(2, 5), (2, 1), (2, 5), (2, 1)] {
        e.replace(d, def, vec![f.0, v.int(x)]);
        e.evaluate(1).unwrap();
        assert_eq!(e.output(p), Some(v.int(2 * x)));
        assert_eq!(c.own.load(SeqCst), k, "the work done for {x}");
    }
    assert_eq!(c.worked.load(SeqCst), 0, "none by the child");
}

/// `[f]`: twice f by its own work, its child placed, never read.
struct Own(OpId, Arc<Counts>);

impl Operation for Own {
    fn name(&self) -> &'static str {
        "own"
    }
    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let f = cx.args()[0];
        let x = cx.read(Field(f))?.unwrap_or(ValueId::UNIT);
        cx.child_once(self.0, vec![f]);
        self.1.own.fetch_add(1, SeqCst);
        let v = cx.values();
        Ok(v.int(2 * v.as_int(x).unwrap_or(0)))
    }
}

#[test]
fn a_placement_nobody_reads_does_nothing_until_it_is_asked_for() {
    for threads in [1, 4] {
        let c = Arc::new(Counts::default());
        let e = Engine::new();
        let v = e.values();
        let def = e.register(Arc::new(Def));
        let kid = e.register(Arc::new(Kid(c.clone())));
        let placer = e.register(Arc::new(Placer(kid, c.clone())));
        let (f, g) = (v.field("f"), v.field("g"));
        let u = e.new_unit();
        let df = e.push(u, def, vec![f.0, v.int(1)]);
        let dg = e.push(u, def, vec![g.0, v.int(10)]);
        let p = e.push(u, placer, vec![f.0, g.0]);
        let shown = || (c.worked.load(SeqCst), c.own.load(SeqCst));
        let is = |a: i64, b: i64| Some(v.list(vec![v.int(a), v.int(b)]));
        // (on one thread: on more the placer may run before what it reads
        // is defined, and again, a run that asks its child already)
        e.evaluate(1).unwrap();
        assert_eq!(e.output(p), is(10, 2), "-j{threads}: the first build");
        assert_eq!(
            shown(),
            (0, 1),
            "-j{threads}: the placer's own work, none of its child's"
        );
        assert_eq!(c.idle.load(SeqCst), 1);
        // the placer again: its child asked, run once, its output taken
        e.replace(dg, def, vec![g.0, v.int(20)]);
        e.evaluate(threads).unwrap();
        assert_eq!(e.output(p), is(20, 2), "-j{threads}: asked");
        assert_eq!(shown(), (1, 1), "-j{threads}: the work done once, by the child");
        // the placer alone: the child's work stands
        e.replace(dg, def, vec![g.0, v.int(30)]);
        e.evaluate(threads).unwrap();
        assert_eq!(e.output(p), is(30, 2), "-j{threads}: taken again");
        assert_eq!(shown(), (1, 1), "-j{threads}: nothing the child read moved");
        // what the child alone reads
        e.replace(df, def, vec![f.0, v.int(5)]);
        e.evaluate(threads).unwrap();
        assert_eq!(e.output(p), is(30, 10), "-j{threads}: its read moved");
        assert_eq!(shown(), (2, 1), "-j{threads}: it runs again, wanted");
    }
}
