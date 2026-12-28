//! Definitions that settle at quiet points (`Operation::settles_at_quiet`,
//! docs/spec-settle.md): a change by such a node re-asks readers of such
//! operations at once and every other reader at the next quiet point,
//! its read checked again then.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use phitex_defuse::{Ctx, Engine, Field, OpId, Operation, Stop, ValueId, Values};

/// `[name, x]`: defines `name` := x (a text node). Counts its runs.
struct Def {
    runs: AtomicU64,
}

impl Operation for Def {
    fn name(&self) -> &'static str {
        "def"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        cx.define(Field(cx.args()[0]), cx.args()[1]);
        Ok(cx.args()[1])
    }
}

/// `[name, x, from]`: a page-layer node: defines `name` := x, or, with
/// `from` a field, := (the value of `from` reaching it) + x. Settles at
/// quiet points. Counts its runs.
struct Page {
    runs: AtomicU64,
}

impl Operation for Page {
    fn name(&self) -> &'static str {
        "page"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        let v = cx.values();
        let a = cx.args().to_vec();
        let mut x = v.as_int(a[1]).unwrap_or(0);
        if a.len() > 2 && a[2] != ValueId::UNIT {
            let from = cx.read(Field(a[2]))?;
            x += from.and_then(|f| v.as_int(f)).unwrap_or(0);
        }
        let out = v.int(x);
        cx.define(Field(a[0]), out);
        Ok(out)
    }

    fn settles_at_quiet(&self) -> bool {
        true
    }
}

/// `[f, g]`: a text node reading `f` and, with `g` a field, `g`; outputs
/// `f`'s value. Counts its runs.
struct Reader {
    runs: AtomicU64,
}

impl Operation for Reader {
    fn name(&self) -> &'static str {
        "reader"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        let a = cx.args().to_vec();
        let x = cx.read(Field(a[0]))?;
        if a.len() > 1 && a[1] != ValueId::UNIT {
            let _ = cx.read(Field(a[1]))?;
        }
        Ok(x.unwrap_or(ValueId::UNIT))
    }

    fn contributes(&self, _: &[ValueId], _: &Values, _: Field) -> bool {
        false
    }
}

struct Ops {
    e: Engine,
    def: Arc<Def>,
    page: Arc<Page>,
    reader: Arc<Reader>,
    def_op: OpId,
    page_op: OpId,
    reader_op: OpId,
}

fn setup() -> Ops {
    let e = Engine::new();
    let def = Arc::new(Def {
        runs: AtomicU64::new(0),
    });
    let page = Arc::new(Page {
        runs: AtomicU64::new(0),
    });
    let reader = Arc::new(Reader {
        runs: AtomicU64::new(0),
    });
    let def_op = e.register(def.clone());
    let page_op = e.register(page.clone());
    let reader_op = e.register(reader.clone());
    Ops {
        e,
        def,
        page,
        reader,
        def_op,
        page_op,
        reader_op,
    }
}

fn int(e: &Engine, n: phitex_defuse::NodeId) -> Option<i64> {
    e.output(n).and_then(|x| e.values().as_int(x))
}

/// Line: P1 (page: pn := 1), T1 (text: reads pn), P2 (page: pn2 := pn +
/// 1), T2 (text: reads pn2). P1's text is edited to pn := 5. P2, a page
/// node, is re-asked at once; T1, re-asked by the edited P1, is held to
/// the quiet point and runs there; T2, re-asked by P2, a link of the
/// chain P1 started (`Node::run_chained`), at once: each once, one held,
/// one fired, one pass.
#[test]
fn text_readers_of_a_page_value_run_once_at_the_quiet_point() {
    let o = setup();
    let (e, v) = (&o.e, o.e.values());
    let u = e.new_unit();
    let (pn, pn2) = (v.field("pn"), v.field("pn2"));
    let p1 = e.push(u, o.page_op, vec![pn.0, v.int(1), ValueId::UNIT]);
    let t1 = e.push(u, o.reader_op, vec![pn.0]);
    let _p2 = e.push(u, o.page_op, vec![pn2.0, v.int(1), pn.0]);
    let t2 = e.push(u, o.reader_op, vec![pn2.0]);
    let rep = e.evaluate(1).unwrap();
    assert_eq!((int(e, t1), int(e, t2)), (Some(1), Some(2)), "{rep:?}");
    assert_eq!(rep.held_fired, 0, "nothing held on a first run: {rep:?}");
    let (pr, rr) = (o.page.runs.load(Ordering::SeqCst), o.reader.runs.load(Ordering::SeqCst));
    e.replace(p1, o.page_op, vec![pn.0, v.int(5), ValueId::UNIT]);
    let rep = e.evaluate(1).unwrap();
    assert_eq!((int(e, t1), int(e, t2)), (Some(5), Some(6)), "{rep:?}");
    assert_eq!(
        o.page.runs.load(Ordering::SeqCst),
        pr + 2,
        "P1 edited, P2 re-asked at once: {rep:?}"
    );
    assert_eq!(
        o.reader.runs.load(Ordering::SeqCst),
        rr + 2,
        "T1 and T2 once each: {rep:?}"
    );
    assert_eq!(rep.held_deferred, 1, "{rep:?}");
    assert_eq!(rep.held_fired, 1, "{rep:?}");
    assert_eq!(rep.held_passes, 1, "{rep:?}");
    assert!(e.check_invariants().is_empty(), "{:?}", e.check_invariants());
}

/// A held reader that ran meanwhile on the final value is not run again:
/// P (page: pn := 1), A (text: a := 1), T (text: reads pn and a). P is
/// edited to pn := 2 and A to a := 2, in that order on one thread: P's
/// commit holds T's wake; A's commit re-asks T at once (a text change),
/// T runs and reads pn = 2; at the quiet point the held wake finds T's
/// read holding and fires nothing. T ran once.
#[test]
fn a_held_reader_that_read_the_final_value_meanwhile_is_not_run_again() {
    let o = setup();
    let (e, v) = (&o.e, o.e.values());
    let u = e.new_unit();
    let (pn, a) = (v.field("pn"), v.field("a"));
    let p = e.push(u, o.page_op, vec![pn.0, v.int(1), ValueId::UNIT]);
    let an = e.push(u, o.def_op, vec![a.0, v.int(1)]);
    let t = e.push(u, o.reader_op, vec![pn.0, a.0]);
    e.evaluate(1).unwrap();
    assert_eq!(int(e, t), Some(1));
    let rr = o.reader.runs.load(Ordering::SeqCst);
    e.replace(p, o.page_op, vec![pn.0, v.int(2), ValueId::UNIT]);
    e.replace(an, o.def_op, vec![a.0, v.int(2)]);
    let rep = e.evaluate(1).unwrap();
    assert_eq!(int(e, t), Some(2), "{rep:?}");
    assert_eq!(
        o.reader.runs.load(Ordering::SeqCst),
        rr + 1,
        "T ran once, on the final values: {rep:?}"
    );
    assert_eq!(rep.held_deferred, 1, "{rep:?}");
    assert_eq!(rep.held_fired, 0, "the held wake found the read holding: {rep:?}");
    assert_eq!(rep.held_passes, 0, "{rep:?}");
    assert!(e.check_invariants().is_empty(), "{:?}", e.check_invariants());
}

/// A text definition read by a page node is re-asked at once, as before:
/// A (text: a := 1), P (page: pn := a + 10), T (text: reads pn). A is
/// edited: P runs in the same pass, and T, re-asked by P, a link of the
/// chain the edit of A started (`Node::run_chained`), at once: no pass.
#[test]
fn a_page_node_reading_the_text_is_re_asked_at_once() {
    let o = setup();
    let (e, v) = (&o.e, o.e.values());
    let u = e.new_unit();
    let (pn, a) = (v.field("pn"), v.field("a"));
    let an = e.push(u, o.def_op, vec![a.0, v.int(1)]);
    let _p = e.push(u, o.page_op, vec![pn.0, v.int(10), a.0]);
    let t = e.push(u, o.reader_op, vec![pn.0]);
    e.evaluate(1).unwrap();
    assert_eq!(int(e, t), Some(11));
    e.replace(an, o.def_op, vec![a.0, v.int(3)]);
    let rep = e.evaluate(1).unwrap();
    assert_eq!(int(e, t), Some(13), "{rep:?}");
    assert_eq!(rep.held_deferred, 0, "{rep:?}");
    assert_eq!(rep.held_fired, 0, "{rep:?}");
    assert_eq!(rep.held_passes, 0, "{rep:?}");
    assert_eq!(o.def.runs.load(Ordering::SeqCst), 2);
    assert!(e.check_invariants().is_empty(), "{:?}", e.check_invariants());
}

/// Four workers, the first line's shape repeated over forty page nodes
/// and readers, thirty edits: every reader ends on the right value, no
/// wake is lost.
#[test]
fn held_wakes_are_never_lost_on_many_workers() {
    let o = setup();
    let (e, v) = (&o.e, o.e.values());
    let u = e.new_unit();
    let n = 40i64;
    let mut ps = Vec::new();
    let mut ts = Vec::new();
    for i in 0..n {
        let f = v.field(&format!("pn{i}"));
        ps.push(e.push(u, o.page_op, vec![f.0, v.int(i), ValueId::UNIT]));
        ts.push(e.push(u, o.reader_op, vec![f.0]));
    }
    e.evaluate(4).unwrap();
    for round in 1..30 {
        for (i, &p) in ps.iter().enumerate() {
            let f = v.field(&format!("pn{i}"));
            e.replace(p, o.page_op, vec![f.0, v.int(round * 100 + i as i64), ValueId::UNIT]);
        }
        let rep = e.evaluate(4).unwrap();
        for (i, &t) in ts.iter().enumerate() {
            assert_eq!(
                int(e, t),
                Some(round * 100 + i as i64),
                "round {round} reader {i}: {rep:?}"
            );
        }
        assert!(
            e.check_invariants().is_empty(),
            "round {round}: {:?}",
            e.check_invariants()
        );
    }
}

/// `[at, x]`: a page-layer node whose fold stands at node `at` (its raw
/// id): it sets the layer's frontier there (`Ctx::set_frontier`), as the
/// page loop does at a hole. Settles at quiet points.
struct Front;

impl Operation for Front {
    fn name(&self) -> &'static str {
        "front"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let a = cx.args().to_vec();
        let at = cx.values().as_int(a[0]).and_then(|x| u64::try_from(x).ok());
        cx.set_frontier(at.map(phitex_defuse::NodeId::from_raw));
        Ok(a[1])
    }

    fn settles_at_quiet(&self) -> bool {
        true
    }
}

/// A text reader past the layer's frontier, re-asked by a page value,
/// is not held to the quiet point: it waits at the frontier
/// (`Ctx::hold_at_frontier`) and runs once the layer is quiet, in the
/// same pass, on what the pages before it left. Line: F (sets the
/// frontier at A), A (text), P (page: pn := 1), T (text: reads pn). F
/// and P edited (pn := 2): F stands the frontier at A again, P's change
/// reaches T past it. Held, T ran again only at the next quiet point,
/// and a routine after it read what that run left one pass later: a
/// chain through every page, one page a pass (beautybook-en at -j4,
/// "the page layout did not settle after 12 passes", accl 22609).
#[test]
fn a_text_reader_past_the_frontier_waits_there_and_is_not_held() {
    let o = setup();
    let (e, v) = (&o.e, o.e.values());
    let front = e.register(Arc::new(Front));
    let u = e.new_unit();
    let (pn, a) = (v.field("pn"), v.field("a"));
    let f = e.push(u, front, vec![v.int(-1), v.int(0)]);
    let an = e.push(u, o.def_op, vec![a.0, v.int(1)]);
    let p = e.push(u, o.page_op, vec![pn.0, v.int(1), ValueId::UNIT]);
    let t = e.push(u, o.reader_op, vec![pn.0]);
    e.evaluate(1).unwrap();
    assert_eq!(int(e, t), Some(1));
    let at = i64::try_from(an.raw()).expect("an id");
    e.replace(f, front, vec![v.int(at), v.int(1)]);
    e.replace(p, o.page_op, vec![pn.0, v.int(2), ValueId::UNIT]);
    let rep = e.evaluate(1).unwrap();
    assert_eq!(int(e, t), Some(2), "{rep:?}");
    assert_eq!(rep.held_deferred, 0, "T past the frontier is not held: {rep:?}");
    assert_eq!(rep.held_passes, 0, "no pass: {rep:?}");
    assert!(e.check_invariants().is_empty(), "{:?}", e.check_invariants());
}

/// `[f]`: reads f and counts its runs begun.
struct CountedReader(Arc<std::sync::atomic::AtomicUsize>);

impl Operation for CountedReader {
    fn name(&self) -> &'static str {
        "counted-reader"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let f = Field(cx.args()[0]);
        Ok(cx.read(f)?.unwrap_or(ValueId::UNIT))
    }
}

/// A reader that stopped at the frontier once is not begun past it again:
/// its run would stop at the same read, its work thrown away (Grail's
/// `\end{document}` piece, 65-100 ms of commands an edit, mc 79308). Line
/// as in the test above: the first edit's T begins, stops at the frontier
/// and begins again; the second's begins once, with the same answer.
#[test]
fn a_reader_held_at_the_frontier_waits_there_before_its_next_run() {
    let o = setup();
    let (e, v) = (&o.e, o.e.values());
    let front = e.register(Arc::new(Front));
    let begun = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let reader = e.register(Arc::new(CountedReader(begun.clone())));
    let u = e.new_unit();
    let (pn, a) = (v.field("pn"), v.field("a"));
    let f = e.push(u, front, vec![v.int(-1), v.int(0)]);
    let an = e.push(u, o.def_op, vec![a.0, v.int(1)]);
    let p = e.push(u, o.page_op, vec![pn.0, v.int(1), ValueId::UNIT]);
    let t = e.push(u, reader, vec![pn.0]);
    e.evaluate(1).unwrap();
    assert_eq!(int(e, t), Some(1));
    let at = i64::try_from(an.raw()).expect("an id");
    let count = |x: i64, keep: i64| {
        begun.store(0, std::sync::atomic::Ordering::Relaxed);
        e.replace(f, front, vec![v.int(at), v.int(keep)]);
        e.replace(p, o.page_op, vec![pn.0, v.int(x), ValueId::UNIT]);
        let rep = e.evaluate(1).unwrap();
        assert_eq!(int(e, t), Some(x), "{rep:?}");
        begun.load(std::sync::atomic::Ordering::Relaxed)
    };
    assert_eq!(count(2, 1), 2, "stops at the frontier, then runs");
    assert_eq!(count(3, 2), 1, "waits for the frontier first");
    assert!(e.check_invariants().is_empty(), "{:?}", e.check_invariants());
}

/// `[f, x]`: a page-layer node that predicts `f` := x and whose run
/// panics. Settles at quiet points.
struct PanicPage;

impl Operation for PanicPage {
    fn name(&self) -> &'static str {
        "panic-page"
    }

    fn run(&self, _: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        panic!("a routine that fails on inputs that hold");
    }

    fn predicted_defs(&self, args: &[ValueId], _: &Values) -> Option<Vec<(Field, ValueId)>> {
        Some(vec![(Field(args[0]), args[1])])
    }

    fn settles_at_quiet(&self) -> bool {
        true
    }
}

/// A text reader of a page node's prediction waits for its commit
/// (`Ctx::wait_for_settling`), but not for one whose run panicked on
/// inputs that hold, held for the evaluation's decision: no commit of it
/// comes, and the reader, let go at each quiet point, waited again each
/// time, and the evaluation never ended (latex_minutes_Protokol: its
/// readers ran 80 000 times each in 150 s, accl 22791). Here the
/// evaluation ends, with the panic.
#[test]
fn a_reader_does_not_wait_for_a_page_node_whose_run_panicked() {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let o = setup();
        let (e, v) = (&o.e, o.e.values());
        let pp = e.register(Arc::new(PanicPage));
        let u = e.new_unit();
        let pn = v.field("pn");
        e.push(u, pp, vec![pn.0, v.int(1)]);
        e.push(u, o.reader_op, vec![pn.0]);
        let r = e.evaluate(1).map(|_| ()).map_err(|x| x.to_string());
        let _ = tx.send(r);
    });
    let r = rx
        .recv_timeout(std::time::Duration::from_secs(60))
        .expect("the evaluation ends");
    let err = r.expect_err("the panic is the evaluation's failure");
    assert!(err.contains("panicked"), "{err}");
}

/// `[f]`: a text node reading `f`, its output `f`'s value; keeps the
/// cause each of its runs is told (`Ctx::woken_by`).
struct WokeReader {
    woke: std::sync::Mutex<Vec<Option<phitex_defuse::Cause>>>,
}

impl Operation for WokeReader {
    fn name(&self) -> &'static str {
        "woke-reader"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        self.woke.lock().unwrap().push(cx.woken_by());
        let x = cx.read(Field(cx.args()[0]))?;
        Ok(x.unwrap_or(ValueId::UNIT))
    }
}

/// `[at, f]`: a page-layer node whose frontier stands at node `at`
/// while `f` read at its unit's end is 1, and is past everything once it
/// is not (the loop at a hole, then past it). Settles at quiet points.
struct FrontWhile;

impl Operation for FrontWhile {
    fn name(&self) -> &'static str {
        "front-while"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let v = cx.values();
        let a = cx.args().to_vec();
        let at = v.as_int(a[0]).and_then(|x| u64::try_from(x).ok());
        let x = match cx.read_at(Field(a[1]), phitex_defuse::At::End(cx.unit()))? {
            phitex_defuse::FieldAt::Def(x, _) => v.as_int(x),
            _ => None,
        };
        cx.set_frontier(if x == Some(1) {
            at.map(phitex_defuse::NodeId::from_raw)
        } else {
            None
        });
        Ok(ValueId::UNIT)
    }

    fn settles_at_quiet(&self) -> bool {
        true
    }
}

/// A run held at the frontier (`Ctx::hold_at_frontier`) and released when
/// the frontier passes it (`sched::release_frontier`) runs for the cause
/// that woke it, not a structural one. Released as `Cause::Structure`
/// with no site, its run was told no cause (`Ctx::woken_by`): attributed
/// to no field (amsldoc, a paragraph added: 69 runs of 890 ms
/// "Structure", each first woken by a changed page-layer field), and a
/// run going on from a checkpoint before the change's site went back to
/// its start instead. Line: F (frontier at A while `go` is 1 at the
/// end), A, T (reads `pn`, edited), P (page: `go` := 2). F, T and P
/// edited: F stands the frontier at A, T past it is held, P's change
/// moves F's frontier past T, and T is released told its edit.
#[test]
fn a_run_released_at_the_frontier_keeps_the_cause_that_woke_it() {
    let o = setup();
    let (e, v) = (&o.e, o.e.values());
    let front = e.register(Arc::new(FrontWhile));
    let wr = Arc::new(WokeReader {
        woke: std::sync::Mutex::new(Vec::new()),
    });
    let wop = e.register(wr.clone());
    let u = e.new_unit();
    let (pn, go, a) = (v.field("pn"), v.field("go"), v.field("a"));
    let f = e.push(u, front, vec![v.int(-1), go.0]);
    let an = e.push(u, o.def_op, vec![a.0, v.int(1)]);
    let t = e.push(u, wop, vec![pn.0]);
    let p = e.push(u, o.page_op, vec![go.0, v.int(1), ValueId::UNIT]);
    e.push(u, o.page_op, vec![pn.0, v.int(5), ValueId::UNIT]);
    e.evaluate(1).unwrap();
    wr.woke.lock().unwrap().clear();
    let held = e.frontier_held();
    let at = i64::try_from(an.raw()).expect("an id");
    e.replace(f, front, vec![v.int(at), go.0]);
    e.replace(t, wop, vec![pn.0, v.int(0)]);
    e.replace(p, o.page_op, vec![go.0, v.int(2), ValueId::UNIT]);
    let rep = e.evaluate(1).unwrap();
    let woke = wr.woke.lock().unwrap().clone();
    assert!(e.frontier_held() > held, "T was held at the frontier: {woke:?} {rep:?}");
    assert!(woke.len() >= 2, "T ran, was held, ran again: {woke:?}");
    assert!(
        woke.iter().all(|c| matches!(c, Some(phitex_defuse::Cause::Edited))),
        "each run of T is told its edit: {woke:?}"
    );
}

/// `[ms, def, reads...]`: reads each field, sleeps `ms` milliseconds,
/// defines `def` (a field, or UNIT for none) := 1 + the sum of what it
/// read. Keeps each run's sum once its reads are made.
struct Slow(Arc<std::sync::Mutex<Vec<i64>>>);

impl Operation for Slow {
    fn name(&self) -> &'static str {
        "slow"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let v = cx.values();
        let a = cx.args().to_vec();
        let mut sum = 1;
        for &f in &a[2..] {
            sum += cx.read(Field(f))?.and_then(|x| v.as_int(x)).unwrap_or(0);
        }
        self.0.lock().unwrap().push(sum);
        let ms = v.as_int(a[0]).and_then(|x| u64::try_from(x).ok()).unwrap_or(0);
        std::thread::sleep(std::time::Duration::from_millis(ms));
        let out = v.int(sum);
        if a[1] != ValueId::UNIT {
            cx.define(Field(a[1]), out);
        }
        Ok(out)
    }
}

/// [`Slow`], its time spent as a long run's is, checking as it goes: what
/// waits behind it is offered to the workers with nothing to do.
struct Checks(Slow);

impl Operation for Checks {
    fn name(&self) -> &'static str {
        "checks"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let v = cx.values();
        let a = cx.args().to_vec();
        let mut sum = 1;
        for &f in &a[2..] {
            sum += cx.read(Field(f))?.and_then(|x| v.as_int(x)).unwrap_or(0);
        }
        self.0.0.lock().unwrap().push(sum);
        for _ in 0..v.as_int(a[0]).unwrap_or(0) {
            std::thread::sleep(std::time::Duration::from_millis(1));
            cx.tick(1)?;
        }
        cx.define(Field(a[1]), v.int(sum));
        Ok(v.int(sum))
    }
}

/// `[at, ms, f, x]`: sleeps `ms` milliseconds, then in one commit stands
/// the frontier at node `at` (-1: none) and defines f := x, a page value.
struct FrontPage;

impl Operation for FrontPage {
    fn name(&self) -> &'static str {
        "front-page"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let v = cx.values();
        let a = cx.args().to_vec();
        let ms = v.as_int(a[1]).and_then(|x| u64::try_from(x).ok()).unwrap_or(0);
        std::thread::sleep(std::time::Duration::from_millis(ms));
        let at = v.as_int(a[0]).and_then(|x| u64::try_from(x).ok());
        cx.set_frontier(at.map(phitex_defuse::NodeId::from_raw));
        cx.define(Field(a[2]), a[3]);
        Ok(a[3])
    }

    fn settles_at_quiet(&self) -> bool {
        true
    }
}

/// A run held at the frontier that reads what an earlier held one
/// defines runs after it: past the frontier with every run at work past
/// it too, the earliest held goes first and the others in turn; at the
/// quiet point all go together, and one that waited for an earlier one's
/// commit (`sched::work`'s chain hold) waits on for it, not let go on its
/// prediction with it. Let go together with it, a later one ran on what
/// the earlier one had yet to define, and ran again once it had (beamer
/// at -j32, a letter typed: 285 runs and 2.5 s on 2 tries of 3; this test
/// red on every try with the quiet point letting the waiter go). Line: F
/// (a settling node, after a sleep, in one commit: the frontier at A and
/// the page value pn), A, S (text, slow, reads nothing the page layer
/// defines), T1 (reads pn, slow, defines x), T2 (reads pn and x). F and
/// S edited, at 4 threads: T1 waits for S (a long run), T2 for T1, T1 is
/// held at the frontier F stands and let go at the quiet point after S.
/// What T2 read is checked, not how often it began: never the new pn with
/// T1's old x.
#[test]
fn runs_held_at_the_frontier_are_let_go_the_earliest_first() {
    for _ in 0..6 {
        let o = setup();
        let (e, v) = (&o.e, o.e.values());
        let front = e.register(Arc::new(FrontPage));
        let n = || Arc::new(std::sync::Mutex::new(Vec::new()));
        let (cs, c1, c2) = (n(), n(), n());
        let (s_op, t1_op, t2_op) = (
            e.register(Arc::new(Slow(cs.clone()))),
            e.register(Arc::new(Slow(c1.clone()))),
            e.register(Arc::new(Slow(c2.clone()))),
        );
        let u = e.new_unit();
        let (pn, a, x, y) = (v.field("pn"), v.field("a"), v.field("x"), v.field("y"));
        let f = e.push(u, front, vec![v.int(-1), v.int(0), pn.0, v.int(1)]);
        let an = e.push(u, o.def_op, vec![a.0, v.int(1)]);
        let s = e.push(u, s_op, vec![v.int(0), y.0]);
        let _t1 = e.push(u, t1_op, vec![v.int(150), x.0, pn.0]);
        let t2 = e.push(u, t2_op, vec![v.int(0), ValueId::UNIT, pn.0, x.0]);
        e.evaluate(4).unwrap();
        assert_eq!(int(e, t2), Some(1 + 1 + 2));
        let at = i64::try_from(an.raw()).expect("an id");
        c2.lock().unwrap().clear();
        e.replace(f, front, vec![v.int(at), v.int(30), pn.0, v.int(2)]);
        e.replace(s, s_op, vec![v.int(400), y.0]);
        let rep = e.evaluate(4).unwrap();
        assert_eq!(int(e, t2), Some(1 + 2 + 3), "{rep:?}");
        let seen = c2.lock().unwrap().clone();
        assert!(
            !seen.contains(&(1 + 2 + 2)),
            "T2 went on with the new pn and T1's old x: it read {seen:?}: {rep:?}"
        );
        assert!(e.check_invariants().is_empty(), "{:?}", e.check_invariants());
    }
}

/// `[x, f]`: a page's routine: f := x, asked for at once by the text that
/// reads it; nothing where x is 0.
struct Conflict;

impl Operation for Conflict {
    fn name(&self) -> &'static str {
        "conflict"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let a = cx.args().to_vec();
        if cx.values().as_int(a[0]) != Some(0) {
            cx.define(Field(a[1]), a[0]);
        }
        Ok(a[0])
    }

    fn settles_at_quiet(&self) -> bool {
        true
    }

    fn settles_now(&self, _: Field, _: &Values) -> bool {
        true
    }
}

/// A definition a routine withdraws asks the text that read it once the
/// layer's frontier has passed that text, not when the line is next quiet:
/// line R (the routine), T (reads f), A, F (the layer: after 30 ms the
/// frontier at `at`), S (text, 400 ms). With the frontier past T, T has run
/// before S is through; with it at T itself, whose page is still being made,
/// T waits for the quiet point.
#[test]
fn a_withdrawn_definition_asks_its_reader_once_the_layer_has_passed() {
    for passed in [true, false] {
        let o = setup();
        let (e, v) = (&o.e, o.e.values());
        let conflict = e.register(Arc::new(Conflict));
        let front = e.register(Arc::new(FrontPage));
        let slow = e.register(Arc::new(Slow(Arc::default())));
        let order = Arc::new(std::sync::Mutex::new(Vec::new()));
        let noted = e.register(Arc::new(Noted(order.clone())));
        let u = e.new_unit();
        let [f, a, pn, y] = ["f", "a", "pn", "y"].map(|n| v.field(n));
        let r = e.push(u, conflict, vec![v.int(1), f.0]);
        let t = e.push(u, noted, vec![f.0]);
        let an = e.push(u, o.def_op, vec![a.0, v.int(1)]);
        let l = e.push(u, front, vec![v.int(-1), v.int(0), pn.0, v.int(1)]);
        let s = e.push(u, slow, vec![v.int(0), y.0]);
        e.evaluate(4).unwrap();
        assert_eq!(int(e, t), Some(1));
        order.lock().unwrap().clear();
        let at = i64::try_from(if passed { an } else { t }.raw()).expect("an id");
        let t0 = std::time::Instant::now();
        e.replace(r, conflict, vec![v.int(0), f.0]);
        e.replace(l, front, vec![v.int(at), v.int(30), pn.0, v.int(2)]);
        e.replace(s, slow, vec![v.int(400), y.0]);
        let rep = e.evaluate(4).unwrap();
        assert_eq!(int(e, t), Some(0), "{rep:?}");
        let ran: Vec<bool> = order
            .lock()
            .unwrap()
            .iter()
            .map(|x: &std::time::Instant| x.duration_since(t0).as_millis() < 300)
            .collect();
        assert_eq!(ran, [passed], "one run, before the text after it is through: {rep:?}");
        assert!(e.check_invariants().is_empty(), "{:?}", e.check_invariants());
    }
}

/// `[c, d, s]`: a piece of text, its lines (in s) by what a page after it
/// tells it, c and d defined or not: the next of four states in a ring (c:
/// 2, d: 1; 0, 1, 3, 2).
struct Lines;

impl Operation for Lines {
    fn name(&self) -> &'static str {
        "lines"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let a = cx.args().to_vec();
        let mut told = 0;
        for &f in &a[..2] {
            let is = cx.read_at(Field(f), phitex_defuse::At::End(cx.unit()))?;
            told = 2 * told + usize::from(matches!(is, phitex_defuse::FieldAt::Def(..)));
        }
        cx.contribute(Field(a[2]), cx.values().int([1, 3, 0, 2][told]));
        Ok(ValueId::UNIT)
    }
}

/// `[c, d, s, on, at]`: the page of the text before it: its frontier at
/// node `at`, past that text, and with `on` 1 it defines c and d as s says.
struct Tells;

impl Operation for Tells {
    fn name(&self) -> &'static str {
        "tells"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let a = cx.args().to_vec();
        let int = |x| cx.values().as_int(x).unwrap_or(0);
        let (on, at) = (int(a[3]) == 1, int(a[4]).unsigned_abs());
        let one = cx.values().int(1);
        let lines = cx.fold(Field(a[2]), None, None)?;
        let says = cx.values().as_int(lines).unwrap_or(0);
        cx.set_frontier(Some(phitex_defuse::NodeId::from_raw(at)));
        for (f, bit) in [(a[0], 2), (a[1], 1)] {
            if on && says & bit != 0 {
                cx.define(Field(f), one);
            }
        }
        Ok(lines)
    }

    fn settles_at_quiet(&self) -> bool {
        true
    }

    fn settles_now(&self, _: Field, _: &Values) -> bool {
        true
    }
}

/// A piece of text and its page that never agree, the page telling the piece
/// two things in turn and taking them back in turn: the quiet points count
/// the turns, and the evaluation ends with an error. (A withdrawal fired
/// early each time, no turn needed a quiet point. Of two states alone the
/// nodes' runs before the last stand, `Ctx::last_run_stands`, and move no
/// frontier.)
#[test]
#[cfg_attr(debug_assertions, ignore = "a debug build stops at the count")]
fn a_page_that_never_settles_ends_the_evaluation() {
    for threads in [1, 4] {
        let e = Engine::new();
        let v = e.values();
        e.set_limits(phitex_defuse::Limits {
            time: Some(std::time::Duration::from_secs(10)),
            ..phitex_defuse::Limits::default()
        });
        let def = e.register(Arc::new(Def {
            runs: AtomicU64::new(0),
        }));
        let (lines, tells) = (e.register(Arc::new(Lines)), e.register(Arc::new(Tells)));
        let [a, c, d, s] = ["a", "c", "d", "s"].map(|n| v.field(n));
        e.declare_accumulator(s, Arc::new(phitex_defuse::SumMonoid));
        let u = e.new_unit();
        e.push(u, lines, vec![c.0, d.0, s.0]);
        let at = e.push(u, def, vec![a.0, v.int(1)]);
        let at = v.int(i64::try_from(at.raw()).expect("an id"));
        let p = e.push(u, tells, vec![c.0, d.0, s.0, v.int(0), at]);
        e.evaluate(threads).unwrap();
        assert_eq!(int(&e, p), Some(1));
        e.replace(p, tells, vec![c.0, d.0, s.0, v.int(1), at]);
        let r = e.evaluate(threads);
        assert!(
            matches!(r, Err(phitex_defuse::EvalError::Unsettled { .. })),
            "-j{threads}: {r:?}"
        );
    }
}

/// `[f]`: f's value, 0 for none; notes when it ran.
struct Noted(Arc<std::sync::Mutex<Vec<std::time::Instant>>>);

impl Operation for Noted {
    fn name(&self) -> &'static str {
        "noted"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let f = Field(cx.args()[0]);
        let n = cx.read(f)?.and_then(|x| cx.values().as_int(x)).unwrap_or(0);
        self.0.lock().unwrap().push(std::time::Instant::now());
        Ok(cx.values().int(n))
    }
}

/// The same with one more after them, T3 (reads pn and what T2 defines of
/// x): it waits for T2, which waits for T1, which the quiet point lets go.
/// T3 waits on too: let go there, for T2 was not itself let go, it ran on
/// the new pn and T2's old value.
#[test]
fn a_run_waiting_for_one_that_waits_on_waits_on() {
    for _ in 0..6 {
        let o = setup();
        let (e, v) = (&o.e, o.e.values());
        let front = e.register(Arc::new(FrontPage));
        let n = || Arc::new(std::sync::Mutex::new(Vec::new()));
        let (cs, c1, c2, c3) = (n(), n(), n(), n());
        let (s_op, t1_op, t2_op, t3_op) = (
            e.register(Arc::new(Slow(cs.clone()))),
            e.register(Arc::new(Checks(Slow(c1.clone())))),
            e.register(Arc::new(Slow(c2.clone()))),
            e.register(Arc::new(Slow(c3.clone()))),
        );
        let u = e.new_unit();
        let [pn, a, x, y, z] = ["pn", "a", "x", "y", "z"].map(|n| v.field(n));
        let f = e.push(u, front, vec![v.int(-1), v.int(0), pn.0, v.int(1)]);
        let an = e.push(u, o.def_op, vec![a.0, v.int(1)]);
        let s = e.push(u, s_op, vec![v.int(0), y.0]);
        e.push(u, t1_op, vec![v.int(150), x.0, pn.0]);
        e.push(u, t2_op, vec![v.int(0), z.0, pn.0, x.0]);
        let t3 = e.push(u, t3_op, vec![v.int(0), ValueId::UNIT, pn.0, z.0]);
        e.evaluate(4).unwrap();
        // (an edit of pn alone: T2 moves what T3 has read, which waits for
        // it from then on)
        e.replace(f, front, vec![v.int(-1), v.int(0), pn.0, v.int(2)]);
        e.evaluate(4).unwrap();
        let was = int(e, t3).unwrap();
        let old = c3.lock().unwrap().last().copied().unwrap();
        c3.lock().unwrap().clear();
        let at = i64::try_from(an.raw()).expect("an id");
        e.replace(f, front, vec![v.int(at), v.int(30), pn.0, v.int(3)]);
        e.replace(s, s_op, vec![v.int(400), y.0]);
        let rep = e.evaluate(4).unwrap();
        let (now, seen) = (int(e, t3).unwrap(), c3.lock().unwrap().clone());
        assert_eq!(seen.last(), Some(&now), "{rep:?}");
        assert_ne!((was, old), (now, now));
        // (pn moved by one: the new one beside T2's old value)
        assert!(
            !seen.contains(&(old + 1)),
            "T3 went on with the new pn and T2's old value: it read {seen:?}, {old} before: {rep:?}"
        );
        assert!(e.check_invariants().is_empty(), "{:?}", e.check_invariants());
    }
}

/// `[f]`: reads f before its placer (`Ctx::read_before_placer`).
struct BeforeReader;

impl Operation for BeforeReader {
    fn name(&self) -> &'static str {
        "before-reader"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        cx.read_before_placer();
        Ok(cx.read(Field(cx.args()[0]))?.unwrap_or(ValueId::UNIT))
    }
}

/// `[f]`: places a before-reader child on f, outputs its output.
struct BeforePlacer(OpId);

impl Operation for BeforePlacer {
    fn name(&self) -> &'static str {
        "before-placer"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let i = cx.child(self.0, vec![cx.args()[0]]);
        Ok(cx.placed_output_or(i, ValueId::UNIT))
    }
}

/// A child reading before its placer (a picture in a figure's run) where
/// the layer's frontier stands at the placer is not held there: its read
/// is made where the placer stands, before which the layer places
/// nothing more. Held by its own position, after the placer's, its run
/// was thrown away and made again (Grail's added figure: a 1.8 s TikZ
/// child run twice, accl 25835). Line: F (frontier), P (page: pn := 1),
/// Q (placer of C, reading pn). F stands the frontier at Q, P edited.
#[test]
fn a_child_reading_before_its_placer_is_not_held_at_its_placers_frontier() {
    let o = setup();
    let (e, v) = (&o.e, o.e.values());
    let front = e.register(Arc::new(Front));
    let child = e.register(Arc::new(BeforeReader));
    let placer = e.register(Arc::new(BeforePlacer(child)));
    let u = e.new_unit();
    let pn = v.field("pn");
    let f = e.push(u, front, vec![v.int(-1), v.int(0)]);
    let p = e.push(u, o.page_op, vec![pn.0, v.int(1), ValueId::UNIT]);
    let q = e.push(u, placer, vec![pn.0]);
    e.evaluate(1).unwrap();
    assert_eq!(int(e, q), Some(1));
    let at = i64::try_from(q.raw()).expect("q id");
    e.replace(f, front, vec![v.int(at), v.int(1)]);
    e.replace(p, o.page_op, vec![pn.0, v.int(2), ValueId::UNIT]);
    let held = e.frontier_held();
    let rep = e.evaluate(1).unwrap();
    assert_eq!(int(e, q), Some(2), "{rep:?}");
    assert_eq!(e.frontier_held(), held, "the child is not held: {rep:?}");
    assert!(e.check_invariants().is_empty(), "{:?}", e.check_invariants());
}

/// `[from, to]`: a page-layer node: defines `to` := 1 - (the value of
/// `from` reaching it): a routine whose output flips its input. Settles
/// at quiet points. Counts its runs.
struct Flip(Arc<AtomicU64>);

impl Operation for Flip {
    fn name(&self) -> &'static str {
        "flip"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        self.0.fetch_add(1, Ordering::SeqCst);
        let a = cx.args().to_vec();
        let v = cx.values();
        let x = cx.read(Field(a[0]))?.and_then(|x| v.as_int(x)).unwrap_or(0);
        let out = v.int(1 - x);
        cx.define(Field(a[1]), out);
        Ok(out)
    }

    fn settles_at_quiet(&self) -> bool {
        true
    }
}

/// `[from, to]`: a text node: defines `to` := the value of `from`
/// reaching it.
struct Copy;

impl Operation for Copy {
    fn name(&self) -> &'static str {
        "copy"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let a = cx.args().to_vec();
        let x = cx.read(Field(a[0]))?.unwrap_or(ValueId::UNIT);
        cx.define(Field(a[1]), x);
        Ok(x)
    }
}

/// The bound on the page layer's feedback inside a wave, where a
/// routine's re-ask of the text after it is asked at once, not held to
/// the quiet point (`sched::same_wave`): a re-ask goes only to readers
/// after its definer, so a chain of them inside a wave moves on along
/// the line and ends at its end. Here every routine flips what the text
/// after it reads, and that text gives it to the next routine: a clean
/// build settles in its one wave at every thread count, each routine
/// run a bounded number of times, on one thread's values. An edit that
/// flips the first input flips them all and settles too, in one pass:
/// the edited node's change is held, the chain it starts is not
/// (`Node::run_chained`). Held link by link, it moved one routine a pass,
/// and past `Limits::settle_passes` the wakes still held were dropped
/// with the output kept, wrong.
#[test]
fn routines_flipping_the_text_after_them_settle_within_a_wave() {
    let line = |n: usize, threads: usize, edit: bool| {
        let e = Engine::new();
        let v = e.values();
        let runs = Arc::new(AtomicU64::new(0));
        let flip = e.register(Arc::new(Flip(runs.clone())));
        let copy = e.register(Arc::new(Copy));
        let def = e.register(Arc::new(Def {
            runs: AtomicU64::new(0),
        }));
        let u = e.new_unit();
        let first = e.push(u, def, vec![v.field("t0").0, v.int(0)]);
        let mut outs = Vec::new();
        for i in 0..n {
            let (t, x, t2) = (
                v.field(&format!("t{i}")),
                v.field(&format!("x{i}")),
                v.field(&format!("t{}", i + 1)),
            );
            e.push(u, flip, vec![t.0, x.0]);
            outs.push(e.push(u, copy, vec![x.0, t2.0]));
        }
        let mut rep = e.evaluate(threads).unwrap();
        if edit {
            e.replace(first, def, vec![v.field("t0").0, v.int(1)]);
            rep = e.evaluate(threads).unwrap();
        }
        let got: Vec<Option<i64>> = outs.iter().map(|&o| int(&e, o)).collect();
        assert!(
            e.check_invariants().is_empty(),
            "-j{threads}: {:?} {rep:?}",
            e.check_invariants()
        );
        (got, runs.load(Ordering::SeqCst), rep)
    };
    let alt = |n: usize, s: i64| {
        (0..n)
            .map(|i| Some(if i % 2 == 0 { 1 - s } else { s }))
            .collect::<Vec<_>>()
    };
    for threads in [1, 2, 4, 8] {
        for _ in 0..10 {
            let n = 40;
            let (got, runs, rep) = line(n, threads, false);
            assert_eq!(got, alt(n, 0), "-j{threads}: {rep:?}");
            assert_eq!(rep.held_passes, 0, "-j{threads}: one wave: {rep:?}");
            let bound = (n * (n + 1) / 2) as u64;
            assert!(runs <= bound, "-j{threads}: {runs} routine runs for {n}");
            let (got, runs, rep) = line(n, threads, true);
            assert_eq!(got, alt(n, 1), "-j{threads} edited: {rep:?}");
            assert!(rep.held_passes <= 1, "-j{threads} edited: one pass: {rep:?}");
            assert!(
                runs <= 2 * (n * (n + 1) / 2) as u64,
                "-j{threads} edited: {runs} routine runs for {n}"
            );
        }
    }
}

/// `[lab, at, set]`: a page-layer node that reads `lab` as the pass before left
/// it, sets the layer's frontier at node `at` and defines `set` := `lab`.
/// Settles at quiet points.
struct FrontEachPass;

impl Operation for FrontEachPass {
    fn name(&self) -> &'static str {
        "front-each-pass"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let a = cx.args().to_vec();
        if let phitex_defuse::FieldAt::Def(x, _) = cx.read_at(Field(a[0]), phitex_defuse::At::Final)? {
            cx.define(Field(a[2]), x);
        }
        let at = cx.values().as_int(a[1]).and_then(|x| u64::try_from(x).ok());
        cx.set_frontier(at.map(phitex_defuse::NodeId::from_raw));
        Ok(ValueId::UNIT)
    }

    fn settles_at_quiet(&self) -> bool {
        true
    }
}

/// `[set]`: a page-layer node that says when `set` has reached it: the
/// frontier of the second pass stands.
struct Told(Arc<AtomicU64>);

impl Operation for Told {
    fn name(&self) -> &'static str {
        "told"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        if cx.read(Field(cx.args()[0]))?.is_some() {
            self.0.store(1, Ordering::SeqCst);
        }
        Ok(ValueId::UNIT)
    }

    fn settles_at_quiet(&self) -> bool {
        true
    }
}

/// `[lab, w, i]`: a text node, `w` := 0 in the first pass, `i` + 1 in the
/// second, where it ends only once the frontier stands and a run of the reader
/// has seen what the `i` before it left (or `most` ms have gone: it does not
/// run so often).
struct Later {
    set: Arc<AtomicU64>,
    summed: Arc<AtomicU64>,
    most: u64,
}

impl Operation for Later {
    fn name(&self) -> &'static str {
        "later"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let a = cx.args().to_vec();
        let v = cx.values();
        let i = v.as_int(a[2]).unwrap_or(0);
        let x = match cx.read_at(Field(a[0]), phitex_defuse::At::Final)? {
            phitex_defuse::FieldAt::Def(..) => {
                let t = std::time::Instant::now();
                let ready = || {
                    self.set.load(Ordering::SeqCst) == 1
                        && self.summed.load(Ordering::SeqCst) >= (i * (i + 1) / 2).unsigned_abs()
                };
                while !ready() && t.elapsed() < std::time::Duration::from_millis(self.most) {
                    // (what waits behind it on its thread is given to others)
                    cx.tick(1)?;
                    std::thread::sleep(std::time::Duration::from_micros(100));
                }
                i + 1
            }
            _ => {
                // (long, so that others take what waits behind its next run)
                std::thread::sleep(std::time::Duration::from_millis(1));
                0
            }
        };
        cx.define(Field(a[1]), v.int(x));
        Ok(ValueId::UNIT)
    }
}

/// `[pn, w...]`: the reader past the frontier. Its output is `pn` and the sum
/// of the `w`; keeps what each run in the second pass saw.
struct Ahead {
    seen: Arc<std::sync::Mutex<Vec<(i64, i64)>>>,
    summed: Arc<AtomicU64>,
}

impl Operation for Ahead {
    fn name(&self) -> &'static str {
        "ahead"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let a = cx.args().to_vec();
        let v = cx.values();
        let mut sum = 0;
        for &w in &a[1..] {
            sum += cx.read(Field(w))?.and_then(|x| v.as_int(x)).unwrap_or(0);
        }
        let pn = cx.read(Field(a[0]))?.and_then(|x| v.as_int(x)).unwrap_or(-1);
        if sum > 0 {
            self.seen.lock().unwrap().push((pn, sum));
            self.summed.fetch_max(sum.unsigned_abs(), Ordering::SeqCst);
        }
        Ok(v.int(1000 * pn + sum))
    }
}

/// After the loop-back's first pass a node past the page layer's frontier runs
/// on what the last pass left there, three times a pass and no more
/// (`sched::on_last_pass`): one the text before it asks again and again waits
/// for the frontier then. Line: F (the frontier at A, each pass), a long run,
/// A, six text nodes that change what they define in the second pass, each once
/// the reader has seen what the one before it left, P (a page: `pn`, 1 more
/// than the last of them left), the reader, and the loop-back's label. The
/// reader's runs ahead see the last pass's `pn`, which is wrong; it ends on the
/// right one.
#[test]
fn a_node_past_the_frontier_runs_three_times_a_pass_on_the_last_passs_state() {
    for threads in [10, 12] {
        let o = setup();
        let (e, v) = (&o.e, o.e.values());
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (set, summed) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
        let front = e.register(Arc::new(FrontEachPass));
        let told = e.register(Arc::new(Told(set.clone())));
        let later = |most| {
            Arc::new(Later {
                set: set.clone(),
                summed: summed.clone(),
                most,
            })
        };
        let slow = e.register(later(2000));
        let later = e.register(later(1000));
        let ahead = e.register(Arc::new(Ahead {
            seen: seen.clone(),
            summed: summed.clone(),
        }));
        let u = e.new_unit();
        let (lab, pn, a, at) = (v.field("lab"), v.field("pn"), v.field("a"), v.field("at"));
        let w: Vec<Field> = (0..6).map(|i| v.field(&format!("w{i}"))).collect();
        // (the frontier's node named once it is there)
        let f = e.push(u, front, vec![lab.0, v.int(0), at.0]);
        e.push(u, told, vec![at.0]);
        // (a run at work before the frontier: with none, the earliest held
        // reader is let go for it, `Worker::release_past_only`)
        e.push(u, slow, vec![lab.0, v.field("s").0, v.int(100)]);
        let an = e.push(u, o.def_op, vec![a.0, v.int(1)]);
        let id = v.int(i64::try_from(an.raw()).expect("an id"));
        e.replace(f, front, vec![lab.0, id, at.0]);
        for (i, w) in (0..).zip(&w) {
            e.push(u, later, vec![lab.0, w.0, v.int(i)]);
        }
        e.push(u, o.page_op, vec![pn.0, v.int(1), w[5].0]);
        let mut args = vec![pn.0];
        args.extend(w.iter().map(|w| w.0));
        let t = e.push(u, ahead, args);
        e.push(u, o.def_op, vec![lab.0, v.int(1)]);
        let rep = e.evaluate(threads).unwrap();
        // (1 + 2 + ... + 6, and `pn` 6 + 1)
        assert_eq!(int(e, t), Some(7021), "-j{threads}: {rep:?}");
        let seen = seen.lock().unwrap().clone();
        let ahead: Vec<_> = seen.iter().filter(|s| s.0 == 1).copied().collect();
        assert_eq!(ahead, [(1, 1), (1, 3), (1, 6)], "-j{threads}: on the last pass's page");
        assert_eq!(seen.last(), Some(&(7, 21)), "-j{threads}: {seen:?}");
        assert!(e.check_invariants().is_empty(), "{:?}", e.check_invariants());
    }
}
