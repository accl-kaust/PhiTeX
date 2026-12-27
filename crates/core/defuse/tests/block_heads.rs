//! The head of a worker's block (a node dirty before the evaluation, not
//! run yet) runs before the re-asked readers that stand after it on the
//! line: a reader run behind a definer still to run reads what that
//! definer will change and runs again once it has. Taken the other way,
//! a worker ran every reader its block's first definer re-asked before
//! its second definer, and again after each: amsldoc at -j8 fell into
//! 13-15 thousand runs against 4 in a quarter of its builds, its
//! preamble's last block run after 2203 nodes (365 in the rest).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use phitex_defuse::{Ctx, Engine, Field, NodeId, Operation, Stop, ValueId};

/// `[f, x]`: defines `f` := x.
struct Def;

impl Operation for Def {
    fn name(&self) -> &'static str {
        "def"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        cx.define(Field(cx.args()[0]), cx.args()[1]);
        Ok(cx.args()[1])
    }
}

/// `[f...]`: outputs the sum of the fields reaching it. Counts its runs.
struct Sum(AtomicU64);

impl Operation for Sum {
    fn name(&self) -> &'static str {
        "sum"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        self.0.fetch_add(1, Ordering::SeqCst);
        let fs = cx.args().to_vec();
        let mut t = 0;
        for f in fs {
            t += cx.read(Field(f))?.and_then(|x| cx.values().as_int(x)).unwrap_or(0);
        }
        Ok(cx.values().int(t))
    }
}

/// 64 definers (`f_i` := 0), then 200 readers of all of them. An edit
/// sets every `f_i` := 1: the 64 run first, each reader once after them,
/// at one thread and at eight. A reader re-asked by the first definer to
/// commit waits for the edited definers its last run read
/// (`Node::edited`), whatever order the clean build's commits came in:
/// before, it waited only for those whose last commit had moved a reader,
/// and ran beside the rest, again at each of their commits (421 runs for
/// 200 readers at -j8 on a 4-core runner, GitHub gate run 41201269355).
#[test]
fn a_blocks_definers_run_before_the_readers_they_re_ask() {
    const DEFS: usize = 64;
    const READERS: u64 = 200;
    for threads in [1, 8] {
        let e = Engine::new();
        let sum = Arc::new(Sum(AtomicU64::new(0)));
        let def = e.register(Arc::new(Def));
        let sum_op = e.register(sum.clone());
        let v = e.values();
        let u = e.new_unit();
        let fs: Vec<ValueId> = (0..DEFS).map(|i| v.field(&format!("f{i}")).0).collect();
        let defs: Vec<NodeId> = fs.iter().map(|&f| e.push(u, def, vec![f, v.int(0)])).collect();
        let readers: Vec<NodeId> = (0..READERS).map(|_| e.push(u, sum_op, fs.clone())).collect();
        e.evaluate(threads).unwrap();
        for (d, &f) in defs.iter().zip(&fs) {
            e.replace(*d, def, vec![f, v.int(1)]);
        }
        sum.0.store(0, Ordering::SeqCst);
        let rep = e.evaluate(threads).unwrap();
        for r in &readers {
            assert_eq!(e.output(*r).and_then(|x| v.as_int(x)), Some(DEFS as i64), "-j{threads}");
        }
        let runs = sum.0.load(Ordering::SeqCst);
        eprintln!("-j{threads}: {runs} reader runs for {READERS} readers");
        assert!(
            runs == READERS,
            "-j{threads}: {runs} reader runs for {READERS} readers: the readers ran between the definers: {rep:?}"
        );
        assert!(
            e.check_invariants().is_empty(),
            "-j{threads}: {:?}",
            e.check_invariants()
        );
    }
}

/// `[g, x, f]`: defines `g` := x and places `Rest [f, g]` as its continuation.
struct Cut(phitex_defuse::OpId);

impl Operation for Cut {
    fn name(&self) -> &'static str {
        "cut"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let a = cx.args().to_vec();
        cx.define(Field(a[0]), a[1]);
        cx.follow(self.0, vec![a[2], a[0]]);
        Ok(ValueId::UNIT)
    }
}

/// `[f, g]`: `f` := `g`, after a while.
struct Rest;

impl Operation for Rest {
    fn name(&self) -> &'static str {
        "rest"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let a = cx.args().to_vec();
        let x = cx.read(Field(a[1]))?.unwrap_or(ValueId::UNIT);
        std::thread::sleep(std::time::Duration::from_millis(50));
        cx.define(Field(a[0]), x);
        Ok(x)
    }
}

/// An edited node that was cut: what it defines goes on in its rest, which runs
/// after it has committed. Nodes the same edit made after them wait for the
/// rest as for the edited node, and run once.
#[test]
fn a_new_node_waits_for_the_rest_of_the_edited_node_before_it() {
    for threads in [1, 8] {
        let e = Engine::new();
        let sum = Arc::new(Sum(AtomicU64::new(0)));
        let sum_op = e.register(sum.clone());
        let rest = e.register(Arc::new(Rest));
        let cut = e.register(Arc::new(Cut(rest)));
        let v = e.values();
        let u = e.new_unit();
        let (f, g) = (v.field("f").0, v.field("g").0);
        let c = e.push(u, cut, vec![g, v.int(1), f]);
        // (a second evaluation: the holds are an edit's)
        for x in [1, 2] {
            e.replace(c, cut, vec![g, v.int(x), f]);
            e.evaluate(threads).unwrap();
        }
        e.replace(c, cut, vec![g, v.int(3), f]);
        let new: Vec<NodeId> = (0..4).map(|_| e.push(u, sum_op, vec![f])).collect();
        let rep = e.evaluate(threads).unwrap();
        for n in &new {
            assert_eq!(e.output(*n).and_then(|x| v.as_int(x)), Some(3), "-j{threads}");
        }
        assert_eq!(sum.0.load(Ordering::SeqCst), 4, "-j{threads}: each once: {rep:?}");
        assert!(e.check_invariants().is_empty(), "{:?}", e.check_invariants());
    }
}

/// `[g, f]`: places `Rest [f, g]` as its continuation, and nothing else.
struct Mid(phitex_defuse::OpId);

impl Operation for Mid {
    fn name(&self) -> &'static str {
        "mid"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let a = cx.args().to_vec();
        let x = cx.read(Field(a[0]))?.unwrap_or(ValueId::UNIT);
        cx.follow(self.0, vec![a[1], a[0]]);
        Ok(x)
    }
}

/// The rest cut again, at once: from one's commit to the next's mark no new
/// node finds none to wait for (each edited node was clean before its rest was
/// marked: 1 edit in 150 ran the new node twice).
#[test]
fn a_new_node_waits_for_the_rest_of_a_rest_already_run() {
    let e = Engine::new();
    let sum = Arc::new(Sum(AtomicU64::new(0)));
    let sum_op = e.register(sum.clone());
    let rest = e.register(Arc::new(Rest));
    let mid = e.register(Arc::new(Mid(rest)));
    let cut = e.register(Arc::new(CutMid(mid)));
    let v = e.values();
    let u = e.new_unit();
    let (f, g) = (v.field("f").0, v.field("g").0);
    let c = e.push(u, cut, vec![g, v.int(0), f]);
    e.evaluate(8).unwrap();
    for x in 1..60 {
        e.replace(c, cut, vec![g, v.int(x), f]);
        let new = e.push(u, sum_op, vec![f]);
        let before = sum.0.load(Ordering::SeqCst);
        e.evaluate(8).unwrap();
        assert_eq!(e.output(new).and_then(|y| v.as_int(y)), Some(x));
        assert_eq!(sum.0.load(Ordering::SeqCst) - before, 1, "edit {x}: once");
        e.remove(new);
    }
}

/// As `Cut`, its rest a `Mid [g, f]`.
struct CutMid(phitex_defuse::OpId);

impl Operation for CutMid {
    fn name(&self) -> &'static str {
        "cutmid"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let a = cx.args().to_vec();
        cx.define(Field(a[0]), a[1]);
        cx.follow(self.0, vec![a[0], a[2]]);
        Ok(ValueId::UNIT)
    }
}
