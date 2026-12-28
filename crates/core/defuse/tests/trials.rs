//! A node held for one before it is run by a worker with nothing to run,
//! on what stands, its product committed by nobody; its own turn takes
//! that run where every read of it still gives what it gave, and runs
//! again where one does not.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use std::time::{Duration, Instant};

use phitex_defuse::{Ctx, Engine, Field, NodeId, OpId, Operation, Stop, ValueId};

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

#[derive(Default)]
struct Seen {
    /// The last node's runs begun, trials or not.
    begun: AtomicU32,
    /// Its trials.
    tried: AtomicU32,
    /// The node before it waits for one more of them before it ends.
    meet: AtomicBool,
    /// It did not come.
    alone: AtomicBool,
}

fn long(cx: &mut Ctx<'_>) -> Result<(), Stop> {
    let t = Instant::now();
    while t.elapsed() < Duration::from_millis(8) {
        std::thread::sleep(Duration::from_millis(1));
        cx.tick(1)?;
    }
    Ok(())
}

/// `[x, y]`: y = x / 10; while `Seen::meet`, no sooner than the last
/// node has begun a run.
struct Tens(Arc<Seen>);

impl Operation for Tens {
    fn name(&self) -> &'static str {
        "tens"
    }
    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let (x, y) = (Field(cx.args()[0]), Field(cx.args()[1]));
        let v = cx.values();
        let n = cx.read(x)?.and_then(|x| v.as_int(x)).unwrap_or(0);
        let (was, t) = (self.0.begun.load(SeqCst), Instant::now());
        while self.0.meet.load(SeqCst) && self.0.begun.load(SeqCst) == was {
            if t.elapsed() > Duration::from_secs(20) {
                self.0.alone.store(true, SeqCst);
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        long(cx)?;
        cx.define(y, v.int(n / 10));
        Ok(ValueId::UNIT)
    }
}

/// `[x, y, z]`: z = 1000 x + y; `true`: after the nodes before it settle.
struct Last(Arc<Seen>, bool);

impl Operation for Last {
    fn name(&self) -> &'static str {
        "last"
    }
    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let (x, y, z) = (cx.args()[0], cx.args()[1], cx.args()[2]);
        self.0.tried.fetch_add(u32::from(cx.is_trial()), SeqCst);
        self.0.begun.fetch_add(1, SeqCst);
        let v = cx.values();
        let mut n = 1000 * cx.read(Field(x))?.and_then(|x| v.as_int(x)).unwrap_or(0);
        n += cx.read(Field(y))?.and_then(|y| v.as_int(y)).unwrap_or(0);
        if self.1 {
            cx.wait_settled()?;
        }
        long(cx)?;
        cx.define(Field(z), v.int(n));
        Ok(v.int(n))
    }
}

struct Three {
    eng: Engine,
    seen: Arc<Seen>,
    def: (NodeId, OpId),
    last: NodeId,
}

impl Three {
    /// x defined, y made of it, z of both; built at `x`, then edited once
    /// so that y moved: the last node is held for the one before it from
    /// then on.
    fn new(settled: bool, threads: usize) -> Three {
        let eng = Engine::new();
        let seen = Arc::new(Seen::default());
        let (def, tens, last) = (
            eng.register(Arc::new(Def)),
            eng.register(Arc::new(Tens(seen.clone()))),
            eng.register(Arc::new(Last(seen.clone(), settled))),
        );
        let v = eng.values();
        let [x, y, z] = ["x", "y", "z"].map(|n| v.field(n).0);
        let u = eng.new_unit();
        let d = eng.push(u, def, vec![x, v.int(10)]);
        eng.push(u, tens, vec![x, y]);
        let l = eng.push(u, last, vec![x, y, z]);
        eng.evaluate(threads).unwrap();
        let mut me = Three {
            eng,
            seen,
            def: (d, def),
            last: l,
        };
        assert_eq!(me.edit(25, threads).0, 25_002);
        me
    }

    /// x set to `n`: z, and the last node's runs begun.
    fn edit(&mut self, n: i64, threads: usize) -> (i64, u32) {
        let v = self.eng.values();
        let was = self.seen.begun.load(SeqCst);
        let (def, op) = self.def;
        self.eng.replace(def, op, vec![v.field("x").0, v.int(n)]);
        self.eng.evaluate(threads).unwrap();
        let z = self.eng.output(self.last).and_then(|z| v.as_int(z)).unwrap();
        (z, self.seen.begun.load(SeqCst) - was)
    }
}

/// y does not move: the trial, begun while the node before it runs, is the
/// turn's; nothing runs twice.
#[test]
fn a_trial_whose_reads_hold_is_its_turns_run() {
    let mut t = Three::new(false, 4);
    t.seen.meet.store(true, SeqCst);
    assert_eq!(t.edit(27, 4), (27_002, 1));
    assert!(!t.seen.alone.load(SeqCst), "no worker tried the held node");
}

/// y moves: the trial is thrown away and the node runs on the y there is.
#[test]
fn a_trial_with_a_read_that_moved_is_not() {
    let mut t = Three::new(false, 4);
    t.seen.meet.store(true, SeqCst);
    assert_eq!(t.edit(38, 4), (38_003, 2));
    assert!(!t.seen.alone.load(SeqCst), "no worker tried the held node");
    // (and the next edit's is its own)
    assert_eq!(t.edit(39, 4), (39_003, 1));
}

/// A run that must have the nodes before it settled is tried once, and
/// never again.
#[test]
fn a_run_that_waits_for_the_settled_line_is_tried_once() {
    let mut t = Three::new(true, 4);
    t.seen.meet.store(true, SeqCst);
    assert_eq!(t.edit(27, 4).0, 27_002);
    assert!(!t.seen.alone.load(SeqCst), "no worker tried the held node");
    assert_eq!(t.seen.tried.load(SeqCst), 1);
    t.seen.meet.store(false, SeqCst);
    assert_eq!(t.edit(28, 4).0, 28_002);
    assert_eq!(t.seen.tried.load(SeqCst), 1);
}

/// One thread tries nothing.
#[test]
fn one_thread_runs_each_once() {
    let mut t = Three::new(false, 1);
    assert_eq!(t.edit(27, 1), (27_002, 1));
    assert_eq!(t.edit(38, 1), (38_003, 1));
}

/// `[x, y, ms]`: y = x / 10, after `ms` and once the last node has begun a
/// run since the edit (`Seen::meet`).
struct Slow(Arc<Seen>, AtomicU32);

impl Operation for Slow {
    fn name(&self) -> &'static str {
        "slow"
    }
    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let (x, y) = (Field(cx.args()[0]), Field(cx.args()[1]));
        let v = cx.values();
        let ms = v.as_int(cx.args()[2]).unwrap_or(0).unsigned_abs();
        let n = cx.read(x)?.and_then(|x| v.as_int(x)).unwrap_or(0);
        let t = Instant::now();
        while self.0.meet.load(SeqCst) && self.0.begun.load(SeqCst) == self.1.load(SeqCst) {
            if t.elapsed() > Duration::from_secs(20) {
                self.0.alone.store(true, SeqCst);
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
            cx.tick(1)?;
        }
        let t = Instant::now();
        while t.elapsed() < Duration::from_millis(ms) {
            std::thread::sleep(Duration::from_millis(1));
            cx.tick(1)?;
        }
        cx.define(y, v.int(n / 10));
        Ok(ValueId::UNIT)
    }
}

/// `[x, y, z]`: x + y + z, a long run.
struct Sum(Arc<Seen>);

impl Operation for Sum {
    fn name(&self) -> &'static str {
        "sum"
    }
    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        self.0.begun.fetch_add(1, SeqCst);
        let v = cx.values();
        let mut n = 0;
        for f in cx.args().to_vec() {
            n += cx.read(Field(f))?.and_then(|x| v.as_int(x)).unwrap_or(0);
        }
        long(cx)?;
        Ok(v.int(n))
    }
}

/// Held for one node and then for another, a node tried for the first is
/// not tried again for the second: its reads stand, and its turn takes the
/// one trial.
#[test]
fn a_trial_is_kept_while_its_reads_hold() {
    let eng = Engine::new();
    let seen = Arc::new(Seen::default());
    let slow = Arc::new(Slow(seen.clone(), AtomicU32::new(0)));
    let (def, sl, sum) = (
        eng.register(Arc::new(Def)),
        eng.register(slow.clone()),
        eng.register(Arc::new(Sum(seen.clone()))),
    );
    let v = eng.values();
    let [x, y, z] = ["x", "y", "z"].map(|n| v.field(n).0);
    let u = eng.new_unit();
    let d = eng.push(u, def, vec![x, v.int(10)]);
    eng.push(u, sl, vec![x, y, v.int(60)]);
    eng.push(u, sl, vec![x, z, v.int(150)]);
    let l = eng.push(u, sum, vec![x, y, z]);
    eng.evaluate(4).unwrap();
    // (once so that y and z move: it is held for both from then on)
    eng.replace(d, def, vec![x, v.int(25)]);
    eng.evaluate(4).unwrap();
    seen.meet.store(true, SeqCst);
    for n in [26, 27, 28] {
        let was = seen.begun.load(SeqCst);
        slow.1.store(was, SeqCst);
        eng.replace(d, def, vec![x, v.int(n)]);
        eng.evaluate(4).unwrap();
        assert_eq!(eng.output(l).and_then(|x| v.as_int(x)), Some(n + 4));
        assert!(!seen.alone.load(SeqCst), "no worker tried the held node");
        assert_eq!(seen.begun.load(SeqCst) - was, 1, "x = {n}: its runs, trials or not");
    }
}
