//! Predicted start states (`Engine::set_starts`, docs/spec-settled-checks.md):
//! a right one never runs its reader again, a wrong one is always caught,
//! and starts that rest on one another end, at any thread count.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use phitex_defuse::{
    At, Brackets, Cause, Ctx, Effect, Engine, Field, FieldAt, Locality, NodeId, NodeState, OpId, Operation, Start,
    Starts, Stop, ValueId, Values,
};

/// Starts given by a function.
struct By<F>(F);

impl<F: Fn(&Engine, NodeId, OpId, &[ValueId]) -> Option<Arc<Start>> + Send + Sync> Starts for By<F> {
    fn start(&self, e: &Engine, n: NodeId, op: OpId, args: &[ValueId]) -> Option<Arc<Start>> {
        self.0(e, n, op, args)
    }
}

const THREADS: [usize; 5] = [1, 2, 4, 8, 16];

fn mix(a: u64, b: u64) -> u64 {
    let mut x = a ^ b.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    x ^= x >> 31;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^ (x >> 29)
}

/// `[i, work, out, in...]`: reads each `in`, spins `work` rounds, defines
/// `out` := a mix of `i` and what it read. Counts its runs.
#[derive(Default)]
struct Mix {
    runs: AtomicU64,
    /// The nodes run, in the order their runs began.
    ran: std::sync::Mutex<Vec<NodeId>>,
    /// Panics, and spins until stopped, on a value of none it is given.
    strict: std::sync::atomic::AtomicBool,
}

impl Operation for Mix {
    fn name(&self) -> &'static str {
        "mix"
    }

    fn text(&self) -> bool {
        true
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        self.ran.lock().expect("no run panics here").push(cx.node());
        let a = cx.args().to_vec();
        let int = |cx: &Ctx<'_>, x: ValueId| cx.values().as_int(x).unwrap_or(-1).cast_unsigned();
        let mut h = int(cx, a[0]);
        for &f in &a[3..] {
            let x = cx.read(Field(f))?;
            if self.strict.load(Ordering::Relaxed) && x.is_none() {
                // (a guess the text never gives: one node in two panics on
                // it, the other goes round until it is told)
                assert!(h % 2 == 1, "a value no run of the line gives");
                loop {
                    cx.tick(1)?;
                    // (as a TeX run does: every worker on a guess that goes
                    // round, none runs the text that would answer it)
                    cx.yield_to_prefix()?;
                    std::thread::yield_now();
                }
            }
            h = mix(h, x.map_or(u64::MAX, |x| int(cx, x)));
        }
        for i in 0..int(cx, a[1]) {
            // (as a TeX run every few thousand commands: where the front has
            // come to it, it goes on, on the line)
            if i % 1000 == 999 {
                cx.tick(1)?;
            }
            h = std::hint::black_box(mix(h, i));
        }
        let out = cx.values().int((h >> 1).cast_signed());
        cx.define(Field(a[2]), out);
        Ok(out)
    }
}

/// A text of `n` nodes over `k` fields made from `seed`: each reads up to
/// three fields and defines one; every field is defined first.
struct Text {
    eng: Engine,
    op: Arc<Mix>,
    id: OpId,
    nodes: Vec<NodeId>,
}

fn text(seed: u64, n: usize, k: u64, work: i64) -> Text {
    let eng = Engine::new();
    let op = Arc::new(Mix::default());
    let id = eng.register(op.clone());
    let u = eng.new_unit();
    let v = eng.values();
    let f = |i: u64| v.field(&format!("f{i}")).0;
    let mut nodes = Vec::new();
    for i in 0..n as u64 {
        let r = mix(seed, i);
        let mut a = vec![v.int(i.cast_signed()), v.int(work)];
        if i < k {
            a.push(f(i));
        } else {
            a.push(f(r % k));
            a.extend((0..=(r >> 8) % 3).map(|j| f(mix(r, j) % k)));
        }
        nodes.push(eng.push(u, id, a));
    }
    Text { eng, op, id, nodes }
}

fn outs(t: &Text) -> Vec<Option<i64>> {
    t.nodes
        .iter()
        .map(|&n| t.eng.output(n).and_then(|x| t.eng.values().as_int(x)))
        .collect()
}

/// The start of each node by its index: what reached each of its fields in
/// a finished build of the same text.
type Table = Vec<Vec<(String, Option<i64>)>>;

fn table(t: &Text) -> Table {
    let v = t.eng.values();
    t.nodes
        .iter()
        .map(|&n| {
            let a = t.eng.node_info(n).expect("a node").args;
            a[3..]
                .iter()
                .map(|&f| {
                    let x = t.eng.value_reaching(n, Field(f)).and_then(|x| v.as_int(x));
                    (v.as_str(f).expect("a name").to_string(), x)
                })
                .collect()
        })
        .collect()
}

fn give(t: &Text, tb: Table) {
    let id = t.id;
    let p = move |e: &Engine, _: NodeId, op: OpId, args: &[ValueId]| {
        let v: &Values = e.values();
        let i = usize::try_from(v.as_int(args[0])?).ok()?;
        (op == id).then(|| {
            let fs = tb[i].iter().map(|(f, x)| (v.field(f), x.map(|x| v.int(x))));
            Arc::new(Start::new(fs))
        })
    };
    t.eng.set_starts(Arc::new(By(p)));
}

#[test]
fn a_right_start_never_runs_its_reader_again() {
    for seed in 0..12 {
        let first = text(seed, 400, 12, 300);
        first.eng.evaluate(1).expect("evaluates");
        let (want, tb) = (outs(&first), table(&first));
        for n in THREADS {
            let t = text(seed, 400, 12, 300);
            give(&t, tb.clone());
            let r = t.eng.evaluate(n).expect("evaluates");
            assert_eq!(outs(&t), want, "seed {seed} -j{n}");
            let mut ran = t.op.ran.lock().expect("no run panics").clone();
            ran.sort_unstable();
            let twice: Vec<_> = ran
                .windows(2)
                .filter(|w| w[0] == w[1])
                .map(|w| {
                    let v = t.eng.values();
                    let why: Vec<_> = r
                        .rerun_causes
                        .iter()
                        .filter(|c| c.0 == w[0])
                        .map(|c| match &c.1 {
                            Cause::Changed { field, site } => format!("{:?} by {site:?}", v.as_str(field.0)),
                            x => format!("{x:?}"),
                        })
                        .collect();
                    format!("{why:?} {}", t.eng.debug_node(w[0]))
                })
                .collect();
            assert!(
                twice.is_empty(),
                "seed {seed} -j{n}: run again: {twice:?}; {} waits",
                r.waits
            );
            let (used, stood, refuted) = t.eng.starts_checked();
            // (one checked while its first run was at work is checked by that
            // run's commit, and counted in neither)
            assert!(
                refuted == 0 && stood <= used,
                "seed {seed} -j{n}: {used} {stood} {refuted}"
            );
            assert!(n == 1 || used > 0, "seed {seed} -j{n}: no start used");
            assert!(t.eng.check_invariants().is_empty(), "seed {seed} -j{n}");
        }
    }
}

#[test]
fn a_wrong_start_is_always_caught() {
    for seed in 0..40 {
        let first = text(seed, 300, 10, 50);
        first.eng.evaluate(1).expect("evaluates");
        let want = outs(&first);
        // (one start in `every` is wrong in one field; every one for 1)
        for every in [1u64, 3, 20] {
            let mut tb = table(&first);
            for (i, s) in tb.iter_mut().enumerate() {
                let r = mix(seed ^ 77, i as u64);
                if r.is_multiple_of(every) && !s.is_empty() {
                    let k = usize::try_from(r >> 32).expect("64 bits") % s.len();
                    s[k].1 = if r & (1 << 20) == 0 { None } else { Some(1) };
                }
            }
            for n in THREADS {
                let t = text(seed, 300, 10, 50);
                give(&t, tb.clone());
                t.eng.evaluate(n).expect("evaluates");
                assert_eq!(outs(&t), want, "seed {seed} every {every} -j{n}");
                assert!(t.eng.check_invariants().is_empty(), "seed {seed} every {every} -j{n}");
            }
        }
    }
}

/// Every node's start is what the others make from wrong starts, so each
/// confirms the others until the front comes: it ends, on the line's
/// values, each node run at most a few times.
#[test]
fn starts_that_rest_on_one_another_end() {
    for n in THREADS {
        let first = text(5, 200, 1, 50);
        first.eng.evaluate(1).expect("evaluates");
        let want = outs(&first);
        // (one field handed from node to node: each start the output its
        // predecessor makes from its own wrong start)
        let (mut tb, mut x) = (table(&first), Some(12345i64));
        for (i, s) in tb.iter_mut().enumerate() {
            for (_, y) in s.iter_mut() {
                *y = x;
            }
            let reads = s.len();
            let mut h = i as u64;
            for _ in 0..reads {
                h = mix(h, x.map_or(u64::MAX, i64::cast_unsigned));
            }
            for j in 0..50 {
                h = mix(h, j);
            }
            if i > 0 {
                x = Some((h >> 1).cast_signed());
            }
        }
        let t = text(5, 200, 1, 50);
        give(&t, tb);
        let r = t.eng.evaluate(n).expect("evaluates");
        assert_eq!(outs(&t), want, "-j{n}");
        assert!(r.runs < 200 * 40, "-j{n}: {} runs", r.runs);
        assert!(t.eng.check_invariants().is_empty(), "-j{n}");
    }
}

/// A run on a wrong start that panics, or never ends, is run again on the
/// line.
#[test]
fn a_run_lost_on_a_wrong_start_is_taken_off_it() {
    for seed in 0..10 {
        let first = text(seed, 120, 6, 50);
        first.eng.evaluate(1).expect("evaluates");
        let want = outs(&first);
        let mut tb = table(&first);
        for (i, s) in tb.iter_mut().enumerate() {
            if mix(seed, i as u64).is_multiple_of(9)
                && let Some(x) = s.first_mut()
            {
                x.1 = None;
            }
        }
        for n in THREADS {
            let t = text(seed, 120, 6, 50);
            // (every field is defined before it is read: only a wrong start,
            // or the line before a definer has run, gives none)
            t.op.strict.store(true, Ordering::Relaxed);
            give(&t, tb.clone());
            t.eng.evaluate(n).expect("evaluates");
            assert_eq!(outs(&t), want, "seed {seed} -j{n}");
        }
    }
}

/// `[i, n]`: claims its next `n` siblings; outputs a mix of their first
/// arguments.
struct Claimer;

impl Operation for Claimer {
    fn name(&self) -> &'static str {
        "claimer"
    }

    fn text(&self) -> bool {
        true
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let int = |cx: &Ctx<'_>, x: ValueId| cx.values().as_int(x).unwrap_or(-1).cast_unsigned();
        let (mut h, n) = (int(cx, cx.args()[0]), int(cx, cx.args()[1]));
        let n = usize::try_from(n).expect("a small count");
        for i in 0..n {
            if let Some((_, args)) = cx.following(i) {
                h = mix(h, int(cx, args[0]));
            }
        }
        cx.claim(n);
        Ok(cx.values().int((h >> 1).cast_signed()))
    }
}

/// A node said to be claimed is let go where nothing claims it, and one that
/// is claimed and not said to be ends taken: what a text of claims makes is
/// the same whatever its starts say.
#[test]
fn a_start_wrong_about_a_claim_is_caught() {
    let build = |seed: u64| {
        let t = text(seed, 0, 1, 0);
        let claimer = t.eng.register(Arc::new(Claimer));
        let u = t.eng.new_unit();
        let v = t.eng.values();
        let mut nodes = Vec::new();
        for i in 0..200u64 {
            let r = mix(seed, i);
            if r.is_multiple_of(4) {
                nodes.push(t.eng.push(
                    u,
                    claimer,
                    vec![v.int(i.cast_signed()), v.int((r >> 8 & 3).cast_signed())],
                ));
            } else {
                let (a, b) = (
                    v.field(&format!("f{}", r % 5)).0,
                    v.field(&format!("f{}", (r >> 9) % 5)).0,
                );
                nodes.push(t.eng.push(u, t.id, vec![v.int(i.cast_signed()), v.int(200), a, b]));
            }
        }
        Text { nodes, ..t }
    };
    for seed in 0..10 {
        let first = build(seed);
        first.eng.evaluate(1).expect("evaluates");
        let states = |t: &Text| -> Vec<_> {
            t.nodes
                .iter()
                .map(|&n| t.eng.node_info(n).expect("a node").state)
                .collect()
        };
        let (want, taken) = (outs(&first), states(&first));
        // (0: every node right; else one in `wrong` said to be the other)
        for wrong in [0u64, 1, 3] {
            for n in THREADS {
                let t = build(seed);
                let said = taken.clone();
                let p = move |e: &Engine, _: NodeId, _: OpId, args: &[ValueId]| {
                    let i = e.values().as_int(args[0])?.cast_unsigned();
                    let is = said[usize::try_from(i).ok()?] == NodeState::Inert;
                    let flip = wrong != 0 && mix(seed ^ 5, i).is_multiple_of(wrong);
                    (is != flip).then(|| Arc::new(Start::claimed()))
                };
                t.eng.set_starts(Arc::new(By(p)));
                t.eng.evaluate(n).expect("evaluates");
                assert_eq!(states(&t), taken, "seed {seed} wrong {wrong} -j{n}");
                assert_eq!(outs(&t), want, "seed {seed} wrong {wrong} -j{n}");
                assert!(t.eng.check_invariants().is_empty(), "seed {seed} wrong {wrong} -j{n}");
            }
        }
    }
}

/// `[i, f]`: outputs the last definition of `f` on the line, 0 for none.
#[derive(Default)]
struct Last(AtomicU64);

impl Operation for Last {
    fn name(&self) -> &'static str {
        "last"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(match cx.read_at(Field(cx.args()[1]), At::Final)? {
            FieldAt::Def(x, _) => x,
            FieldAt::Unset | FieldAt::Gone => cx.values().int(0),
        })
    }
}

/// The loop-back values given with the starts: right ones run their
/// readers once, wrong ones are caught at the quiet point.
#[test]
fn given_loop_back_values_are_checked() {
    for n in THREADS {
        for wrong in [false, true] {
            let t = text(3, 60, 6, 50);
            let last = Arc::new(Last::default());
            let id = t.eng.register(last.clone());
            // (the readers stand in a unit of their own, its line's end its own)
            let u = t.eng.new_unit();
            let v = t.eng.values();
            let f = |i: i64| v.field(&format!("g{i}"));
            let readers: Vec<_> = (0..8).map(|i| t.eng.push(u, id, vec![v.int(i), f(i).0])).collect();
            for i in 0..8 {
                t.eng.push(u, t.id, vec![v.int(i), v.int(500), f(i).0]);
            }
            let made = |i: i64| {
                let mut h = i.cast_unsigned();
                for j in 0..500 {
                    h = mix(h, j);
                }
                (h >> 1).cast_signed()
            };
            t.eng.set_starts(Arc::new(By(|_: &Engine, _, _, _: &[ValueId]| None)));
            t.eng
                .set_finals((0..8).map(|i| (f(i), Some(v.int(if wrong && i % 2 == 0 { 7 } else { made(i) })))));
            t.eng.evaluate(n).expect("evaluates");
            for (i, &r) in (0..8).zip(&readers) {
                let x = t.eng.output(r).and_then(|x| t.eng.values().as_int(x));
                assert_eq!(x, Some(made(i)), "reader {i} wrong {wrong} -j{n}");
            }
            let runs = last.0.load(Ordering::SeqCst);
            assert_eq!(runs, if wrong { 12 } else { 8 }, "wrong {wrong} -j{n}");
            assert!(t.eng.check_invariants().is_empty(), "wrong {wrong} -j{n}");
        }
    }
}

/// `[i, f, n]`: outputs the value of `f` right after node `n`'s own
/// definitions and which node made it, and how deep in scopes it stands.
#[derive(Default)]
struct After(AtomicU64);

impl Operation for After {
    fn name(&self) -> &'static str {
        "after"
    }

    fn text(&self) -> bool {
        true
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        self.0.fetch_add(1, Ordering::SeqCst);
        let (f, n) = (Field(cx.args()[1]), cx.args()[2]);
        let n = NodeId::from_raw(cx.values().as_int(n).unwrap_or(0).cast_unsigned());
        let depth = i64::from(cx.depth()?);
        let (x, by) = match cx.read_at(f, At::AfterOwn(n))? {
            FieldAt::Def(x, by) => (x, by),
            FieldAt::Unset | FieldAt::Gone => (cx.values().int(0), None),
        };
        let v = cx.values();
        let by = v.int(by.map_or(-1, |b| b.raw().cast_signed()));
        Ok(v.list(vec![x, by, v.int(depth)]))
    }
}

/// A start says what reaches another node, value and definer: right, its
/// reader runs once; wrong in either, it is caught. How deep a reader
/// stands in scopes it never says.
#[test]
fn a_start_at_another_node_is_checked() {
    for n in THREADS {
        for (value, definer) in [(true, true), (false, true), (true, false)] {
            let t = text(11, 0, 1, 0);
            let after = Arc::new(After::default());
            let id = t.eng.register(after.clone());
            let u = t.eng.new_unit();
            let v = t.eng.values();
            let f = v.field("at");
            let first = t.eng.push(u, t.id, vec![v.int(1), v.int(200_000), f.0]);
            let second = t.eng.push(u, t.id, vec![v.int(2), v.int(200_000), f.0]);
            let mut made = 1;
            for j in 0..200_000 {
                made = mix(made, j);
            }
            let made = (made >> 1).cast_signed();
            let r = t.eng.push(u, id, vec![v.int(3), f.0, v.int(first.raw().cast_signed())]);
            let said = if value { made } else { 7 };
            let by = if definer { first } else { second };
            let p = move |e: &Engine, _: NodeId, op: OpId, _: &[ValueId]| {
                let v = e.values();
                (op == id).then(|| {
                    let depth = (v.field("\u{0}depth"), Some(v.int(9)));
                    Arc::new(Start::new([depth]).with_at([(v.field("at"), first, true, (Some(v.int(said)), Some(by)))]))
                })
            };
            t.eng.set_starts(Arc::new(By(p)));
            t.eng.evaluate(n).expect("evaluates");
            let want = v.list(vec![v.int(made), v.int(first.raw().cast_signed()), v.int(0)]);
            let what = format!("value {value} definer {definer} -j{n}");
            assert_eq!(t.eng.output(r), Some(want), "{what}");
            if value && definer {
                assert_eq!(after.0.load(Ordering::SeqCst), 1, "{what}");
            }
            assert!(t.eng.check_invariants().is_empty(), "{what}");
        }
    }
}

/// `[i, f, g]`: reads `f` of the line and `g` of the environment, then asks
/// whether a node before it not run yet may define either.
#[derive(Default)]
struct Asks {
    held: AtomicU64,
}

impl Operation for Asks {
    fn name(&self) -> &'static str {
        "asks"
    }

    fn text(&self) -> bool {
        true
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let (f, g) = (Field(cx.args()[1]), Field(cx.args()[2]));
        let x = cx.read(f)?.unwrap_or(ValueId::UNIT);
        cx.env(g)?;
        cx.depth()?;
        if let Some(h) = cx.hole_before_defining(&[f, g])? {
            self.held.fetch_add(1, Ordering::SeqCst);
            return Err(cx.wait_for_hole(h, true));
        }
        Ok(x)
    }
}

/// A run whose start holds all it read of the line waits for no node
/// before it, whatever it read of the environment.
#[test]
fn a_run_on_its_start_is_held_by_nothing_it_was_given() {
    for n in &THREADS[1..] {
        for given in [true, false] {
            let t = text(13, 0, 1, 0);
            let asks = Arc::new(Asks::default());
            let id = t.eng.register(asks.clone());
            let u = t.eng.new_unit();
            let v = t.eng.values();
            let (f, g) = (v.field("f"), v.field("g"));
            t.eng.set_environment([(g, v.int(5))]);
            let slow = t.eng.push(u, t.id, vec![v.int(1), v.int(2_000_000), f.0]);
            let r = t.eng.push(u, id, vec![v.int(2), f.0, g.0]);
            let mut made = 1;
            for j in 0..2_000_000 {
                made = mix(made, j);
            }
            let made = (made >> 1).cast_signed();
            let p = move |e: &Engine, _: NodeId, op: OpId, _: &[ValueId]| {
                let v = e.values();
                (given && op == id).then(|| Arc::new(Start::new([(v.field("f"), Some(v.int(made)))])))
            };
            t.eng.set_starts(Arc::new(By(p)));
            t.eng.evaluate(*n).expect("evaluates");
            assert_eq!(t.eng.output(r), t.eng.output(slow), "given {given} -j{n}");
            if given {
                assert_eq!(asks.held.load(Ordering::SeqCst), 0, "-j{n}");
            }
        }
    }
}

/// Only a node whose start is wrong runs again: one after it whose start is
/// right keeps its run, whatever the wrong one left on the line until it had
/// run again.
#[test]
fn a_wrong_start_runs_no_reader_with_a_right_one_again() {
    for seed in 0..12 {
        let first = text(seed, 300, 7, 300);
        first.eng.evaluate(1).expect("evaluates");
        let (want, right) = (outs(&first), table(&first));
        let mut wrong = 0;
        let mut tb = right;
        for (i, r) in tb.iter_mut().enumerate() {
            if mix(seed ^ 77, i as u64).is_multiple_of(20)
                && let Some(x) = r.first_mut()
            {
                x.1 = Some(x.1.unwrap_or(0) ^ 1);
                wrong += 1;
            }
        }
        for n in THREADS {
            let t = text(seed, 300, 7, 300);
            give(&t, tb.clone());
            t.eng.evaluate(n).expect("evaluates");
            assert_eq!(outs(&t), want, "seed {seed} -j{n}");
            let runs = t.op.runs.load(Ordering::SeqCst);
            assert!(
                runs <= 300 + wrong,
                "seed {seed} -j{n}: {runs} runs, {wrong} wrong starts"
            );
            assert!(t.eng.check_invariants().is_empty(), "seed {seed} -j{n}");
        }
    }
}

/// A long run on a right start that the front comes to goes on: it is not
/// thrown away, whenever the text before it is done.
#[test]
fn a_long_run_on_a_right_start_is_kept_when_the_front_comes() {
    let build = || {
        let t = text(17, 0, 1, 0);
        let u = t.eng.new_unit();
        let v = t.eng.values();
        let f = |i: i64| v.field(&format!("f{i}")).0;
        let mut nodes = vec![t.eng.push(u, t.id, vec![v.int(0), v.int(100_000), f(0)])];
        for i in 1..12i64 {
            nodes.push(
                t.eng
                    .push(u, t.id, vec![v.int(i), v.int(400_000 * (i % 4)), f(i), f(i - 1)]),
            );
        }
        Text { nodes, ..t }
    };
    let first = build();
    first.eng.evaluate(1).expect("evaluates");
    let (want, tb) = (outs(&first), table(&first));
    for n in THREADS {
        for _ in 0..5 {
            let t = build();
            give(&t, tb.clone());
            t.eng.evaluate(n).expect("evaluates");
            assert_eq!(outs(&t), want, "-j{n}");
            assert_eq!(t.op.runs.load(Ordering::SeqCst), 12, "-j{n}");
        }
    }
}

/// A node pushed (a few, or many as segments of their own) or placed by a run
/// takes the id an earlier build gave the same one, wherever others come
/// between; one the earlier build did not have takes an id it gave to none.
#[test]
fn a_node_pushed_takes_the_id_an_earlier_build_gave_the_same_one() {
    for n in [40i64, 3000] {
        let push = |e: &Engine, xs: &[i64]| -> Vec<u64> {
            let op = e.register(Arc::new(Mix::default()));
            let (u, v) = (e.new_unit(), e.values());
            let args = |&x: &i64| vec![v.int(x), v.int(0), v.field("f").0];
            let mut ids = e.push_named(u, op, xs.iter().map(args).collect(), &[], 2);
            ids.push(e.push(u, op, args(&-1)));
            ids.push(e.insert_before(ids[0], op, args(&-2)));
            ids.iter().map(|x| x.raw()).collect()
        };
        let old: Vec<i64> = (0..n).collect();
        let first = Engine::new();
        let was = push(&first, &old);
        let (ids, count) = first.ids_out();
        // (one more in the middle, one gone)
        let mut xs = old.clone();
        xs.insert(20, 1_000_000);
        xs.remove(30);
        let e = Engine::new();
        e.set_ids(&ids, count);
        let now = push(&e, &xs);
        for (k, x) in xs.iter().enumerate() {
            match usize::try_from(*x).ok().and_then(|i| was[..old.len()].get(i)) {
                Some(&id) => assert_eq!(now[k], id, "{n}: node {x}"),
                None => assert!(now[k] >= count, "{n}: a new node took {}", now[k]),
            }
        }
        assert_eq!(now[xs.len()..], was[old.len()..], "{n}: the two pushed alone");
        e.evaluate(4).expect("evaluates");
        assert!(e.check_invariants().is_empty(), "{n}");
    }
}

/// One node's definition that the earlier build had otherwise makes every
/// start after it wrong in one field: each is put right by what that node
/// left as soon as it is settled, and runs once more, at once and on the rest
/// of its start; none waits for the text above it.
#[test]
fn a_start_is_put_right_by_who_defined_it() {
    for n in &THREADS[1..] {
        let t = text(17, 0, 1, 0);
        let (u, v) = (t.eng.new_unit(), t.eng.values());
        let f = v.field("len");
        // (slow: every reader runs on its start before it ends)
        let set = t.eng.push(u, t.id, vec![v.int(1), v.int(3_000_000), f.0]);
        let nodes: Vec<NodeId> = (0..64)
            .map(|i| {
                t.eng
                    .push(u, t.id, vec![v.int(i), v.int(20_000), v.field(&format!("o{i}")).0, f.0])
            })
            .collect();
        let id = t.id;
        let p = move |e: &Engine, m: NodeId, op: OpId, _: &[ValueId]| {
            let v = e.values();
            (op == id && m != set)
                .then(|| Arc::new(Start::defined([(v.field("len"), (Some(v.int(12_345)), Some(set)))])))
        };
        t.eng.set_starts(Arc::new(By(p)));
        t.eng.evaluate(*n).expect("evaluates");
        let want = text(17, 0, 1, 0);
        let (u, w) = (want.eng.new_unit(), want.eng.values());
        want.eng
            .push(u, want.id, vec![w.int(1), w.int(3_000_000), w.field("len").0]);
        let same: Vec<NodeId> = (0..64)
            .map(|i| {
                let o = w.field(&format!("o{i}"));
                want.eng
                    .push(u, want.id, vec![w.int(i), w.int(20_000), o.0, w.field("len").0])
            })
            .collect();
        want.eng.evaluate(1).expect("evaluates");
        for (a, b) in nodes.iter().zip(&same) {
            let int = |e: &Engine, n: NodeId| e.output(n).and_then(|x| e.values().as_int(x));
            assert_eq!(int(&t.eng, *a), int(&want.eng, *b), "-j{n}");
        }
        let runs = t.op.runs.load(Ordering::SeqCst);
        assert!(runs <= 1 + 2 * 64, "-j{n}: {runs} runs");
        assert_eq!(t.eng.unheld(), Vec::<String>::new(), "-j{n}");
        assert!(t.eng.check_invariants().is_empty(), "-j{n}");
    }
}

/// `[f, x]`: defines `f` := `x` in a scope it opens and closes: over before the
/// next node.
struct Local;

impl Operation for Local {
    fn name(&self) -> &'static str {
        "local"
    }

    fn text(&self) -> bool {
        true
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let (f, x, open) = (
            Field(cx.args()[0]),
            cx.args()[1],
            cx.args()[2] == cx.values().bool(true),
        );
        if open {
            cx.define_with(f, x, Locality::Scope);
        }
        cx.set_effect(Effect::Scope(Brackets {
            closes: u8::from(!open),
            opens: u8::from(open),
            before: false,
        }));
        Ok(ValueId::UNIT)
    }
}

/// What a node the earlier build had not made defines in a group is over with
/// it: a start after the group is not put right by it.
#[test]
fn a_start_is_not_put_right_by_what_a_closed_scope_held() {
    for n in &THREADS[1..] {
        let t = text(19, 0, 1, 0);
        let id = t.eng.register(Arc::new(Local));
        let (u, v) = (t.eng.new_unit(), t.eng.values());
        let f = v.field("len");
        // (ids an earlier build gave to none of these: all are new)
        t.eng.set_ids(&[], 1);
        t.eng.set_environment([(f, v.int(5))]);
        t.eng.push(u, id, vec![f.0, v.int(7), v.bool(true)]);
        t.eng.push(u, id, vec![f.0, v.int(7), v.bool(false)]);
        // (slow, so that the starts after it are used)
        let slow = t.eng.push(u, t.id, vec![v.int(1), v.int(1_000_000), v.field("o").0]);
        let read: Vec<NodeId> = (0..64)
            .map(|i| {
                t.eng
                    .push(u, t.id, vec![v.int(i), v.int(5_000), v.field(&format!("o{i}")).0, f.0])
            })
            .collect();
        let mix = t.id;
        let p = move |e: &Engine, m: NodeId, op: OpId, _: &[ValueId]| {
            let v = e.values();
            (op == mix && m != slow).then(|| Arc::new(Start::defined([(v.field("len"), (Some(v.int(5)), None))])))
        };
        t.eng.set_starts(Arc::new(By(p)));
        t.eng.evaluate(*n).expect("evaluates");
        assert_eq!(t.op.runs.load(Ordering::SeqCst), 1 + read.len() as u64, "-j{n}: runs");
        assert_eq!(t.eng.unheld(), Vec::<String>::new(), "-j{n}");
    }
}

/// The starts a build leaves are what reaches each node: given to a build of
/// the same text, every one stands. (A debug build asks each answer of the
/// line twice, `Reach`.) Among groups too, where a close brings back what the
/// text before the group left.
#[test]
fn the_starts_a_build_leaves_are_right() {
    let build = |given: Option<Vec<(u64, Start)>>, n: usize| {
        let t = text(23, 0, 1, 0);
        let id = t.eng.register(Arc::new(Local));
        let (u, v) = (t.eng.new_unit(), t.eng.values());
        let f = |i: u64| v.field(&format!("f{i}")).0;
        for i in 0..400u64 {
            let r = mix(23, i);
            match r % 8 {
                // (a group that sets a field for one node in it)
                0 if i > 6 => {
                    for (k, open) in [(0, true), (1, false)] {
                        if k == 1 {
                            t.eng.push(
                                u,
                                t.id,
                                vec![v.int(i.cast_signed()), v.int(50), f(20 + i), f((r >> 8) % 6)],
                            );
                        }
                        t.eng.push(u, id, vec![f((r >> 8) % 6), v.int(7), v.bool(open)]);
                    }
                }
                _ => {
                    let mut a = vec![v.int(i.cast_signed()), v.int(50), f(if i < 6 { i } else { r % 6 })];
                    if i >= 6 {
                        a.extend((0..3).map(|j| f(mix(r, j) % 6)));
                    }
                    t.eng.push(u, t.id, a);
                }
            }
        }
        if let Some(xs) = given {
            let xs: std::collections::HashMap<u64, Start> = xs.into_iter().collect();
            t.eng
                .set_starts(Arc::new(By(move |_: &Engine, m: NodeId, _, _: &[ValueId]| {
                    xs.get(&m.raw()).cloned().map(Arc::new)
                })));
        }
        t.eng.evaluate(n).expect("evaluates");
        t
    };
    let first = build(None, 1);
    let left = first.eng.starts_out();
    assert!(left.len() > 400);
    for n in THREADS {
        // (the values, integers and lists of them, are named alike in both stores)
        let t = build(Some(left.clone()), n);
        let (used, _, refuted) = t.eng.starts_checked();
        assert_eq!(refuted, 0, "-j{n}: {used} used");
        assert_eq!(t.eng.starts_out().len(), left.len(), "-j{n}");
        assert_eq!(t.eng.unheld(), Vec::<String>::new(), "-j{n}");
    }
}

/// Starts given by a function, that say who defines otherwise now, as those of
/// an earlier build do: here every node that defines.
struct Says<F>(F);

impl<F: Fn(&Engine, NodeId, OpId, &[ValueId]) -> Option<Arc<Start>> + Send + Sync> Starts for Says<F> {
    fn start(&self, e: &Engine, n: NodeId, op: OpId, args: &[ValueId]) -> Option<Arc<Start>> {
        self.0(e, n, op, args)
    }

    fn moved(&self, _: &Engine, _: NodeId, defs: Vec<(Field, ValueId)>) -> Vec<(Field, ValueId)> {
        defs
    }
}

/// An operation given by a function.
struct Fun<F>(&'static str, F);

impl<F: Fn(&mut Ctx<'_>) -> Result<ValueId, Stop> + Send + Sync> Operation for Fun<F> {
    fn name(&self) -> &'static str {
        self.0
    }

    fn text(&self) -> bool {
        true
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        (self.1)(cx)
    }
}

/// Runs on, at a run's own steps, until `f` holds or for so long that nothing
/// in the text would bring it any more: whether it holds.
fn until(cx: &mut Ctx<'_>, f: impl Fn() -> bool) -> Result<bool, Stop> {
    let t = std::time::Instant::now();
    while !f() && t.elapsed() < std::time::Duration::from_secs(20) {
        cx.tick(1)?;
        std::thread::sleep(std::time::Duration::from_micros(50));
    }
    Ok(f())
}

/// What the text's nodes tell one another: the reader has begun, has run as it
/// should, has committed.
#[derive(Clone, Default)]
struct Told(Arc<[std::sync::atomic::AtomicBool; 3]>);

impl Told {
    fn say(&self, i: usize) {
        self.0[i].store(true, Ordering::SeqCst);
    }

    fn said(&self, i: usize) -> bool {
        self.0[i].load(Ordering::SeqCst)
    }

    /// A node that works on until the reader has run right: the front stands at
    /// it. Outputs whether it did.
    fn slow(&self, e: &Engine) -> OpId {
        let told = self.clone();
        e.register(Arc::new(Fun("slow", move |cx: &mut Ctx<'_>| {
            let x = until(cx, || told.said(1))?;
            Ok(cx.values().bool(x))
        })))
    }

    /// Pushes these nodes, each with text enough before it that another worker
    /// is dealt it (four at a time), and more after them all.
    fn push(e: &Engine, u: phitex_defuse::UnitId, nodes: Vec<(OpId, Vec<ValueId>)>) -> Vec<NodeId> {
        let fill = e.register(Arc::new(Fun("fill", |_: &mut Ctx<'_>| Ok(ValueId::UNIT))));
        let few = |k: usize, n: i64| {
            for i in 0..n {
                e.push(u, fill, vec![e.values().int(i), e.values().str(&k.to_string())]);
            }
        };
        let at = nodes
            .into_iter()
            .enumerate()
            .map(|(k, (op, args))| {
                few(k, 4);
                e.push(u, op, args)
            })
            .collect();
        few(99, 200);
        at
    }

    /// Tells once "done", which the reader defines, is on the line.
    fn done(&self, e: &Engine) -> OpId {
        let told = self.clone();
        e.register(Arc::new(Fun("done", move |cx: &mut Ctx<'_>| {
            let f = cx.values().field("done");
            if cx.read(f)?.is_some() {
                told.say(2);
            }
            Ok(ValueId::UNIT)
        })))
    }

    /// `[f, x]`: defines `f` := `x`, once the reader has begun, or (`done`) has
    /// committed.
    fn set(&self, e: &Engine, done: bool) -> OpId {
        let told = self.clone();
        e.register(Arc::new(Fun("set", move |cx: &mut Ctx<'_>| {
            until(cx, || told.said(if done { 2 } else { 0 }))?;
            let (f, x) = (Field(cx.args()[0]), cx.args()[1]);
            cx.define(f, x);
            Ok(x)
        })))
    }
}

/// A start wrong in what a node before the reader defines now is put right as
/// soon as that node is settled, whatever stands between the two, at work still:
/// where the reader has ended on it, and where it is at work. (Nothing told a
/// run of what moved while its reads were on file nowhere; and the run a
/// correction asked for stood on what the start had said before.)
#[test]
fn a_start_is_put_right_past_a_node_at_work() {
    for (n, long) in [(4, false), (4, true), (8, false), (8, true)] {
        let (e, told) = (Engine::new(), Told::default());
        let (set, slow, done) = (told.set(&e, !long), told.slow(&e), told.done(&e));
        let t = told.clone();
        let read = e.register(Arc::new(Fun("read", move |cx: &mut Ctx<'_>| {
            t.say(0);
            let v = cx.values();
            let x = cx.read(v.field("len"))?.unwrap_or(ValueId::UNIT);
            cx.define(v.field("done"), x);
            if x == v.int(2) {
                t.say(1);
            } else if long {
                until(cx, || t.said(1))?;
            }
            Ok(x)
        })));
        let (u, v) = (e.new_unit(), e.values());
        let len = vec![v.field("len").0, v.int(2)];
        let at = Told::push(&e, u, vec![(set, len), (slow, vec![]), (read, vec![]), (done, vec![])]);
        let (by, mid, r) = (at[0], at[1], at[2]);
        e.set_starts(Arc::new(Says(move |e: &Engine, _: NodeId, op: OpId, _: &[ValueId]| {
            let v = e.values();
            (op == read).then(|| Arc::new(Start::defined([(v.field("len"), (Some(v.int(1)), Some(by)))])))
        })));
        e.evaluate(n).expect("evaluates");
        assert_eq!(e.output(r), Some(v.int(2)), "long {long} -j{n}");
        assert_eq!(
            e.output(mid),
            Some(v.bool(true)),
            "long {long} -j{n}: put right too late"
        );
        assert_eq!(e.unheld(), Vec::<String>::new(), "long {long} -j{n}");
        assert!(e.check_invariants().is_empty(), "long {long} -j{n}");
    }
}

/// A names read is answered by the start, the list and each field it names; one
/// of those defined otherwise now, it is asked again.
#[test]
fn a_names_read_on_a_start_rests_on_the_fields_it_finds() {
    for (n, x) in [(4, 1), (4, -1), (8, 1), (8, -1)] {
        let (e, told) = (Engine::new(), Told::default());
        let list = e.register_projection(Arc::new(|x, v| v.list(vec![x])));
        let class = e.register_projection(Arc::new(|x, _| x));
        let (set, slow) = (told.set(&e, false), told.slow(&e));
        let (t, runs) = (told.clone(), Arc::new(AtomicU64::new(0)));
        let ran = runs.clone();
        let read = e.register(Arc::new(Fun("names", move |cx: &mut Ctx<'_>| {
            t.say(0);
            ran.fetch_add(1, Ordering::SeqCst);
            let v = cx.values();
            let ok = cx.read_names(v.field("list"), list, 0, &[v.field("a")], &[], class)? == Some(true);
            if ok == (x > 0) {
                t.say(1);
            }
            Ok(v.bool(ok))
        })));
        let (u, v) = (e.new_unit(), e.values());
        let names = v.list(vec![v.str("a"), v.str("b")]);
        let defs = [vec![v.field("b").0, v.int(x)], vec![v.field("list").0, names]];
        let mut nodes: Vec<_> = defs.into_iter().map(|a| (set, a)).collect();
        nodes.extend([(slow, vec![]), (read, vec![])]);
        let at = Told::push(&e, u, nodes);
        let (b, l, mid, r) = (at[0], at[1], at[2], at[3]);
        e.set_starts(Arc::new(Says(move |e: &Engine, _: NodeId, op: OpId, _: &[ValueId]| {
            let v = e.values();
            let of = [
                (v.field("list"), (Some(names), Some(l))),
                (v.field("b"), (Some(v.int(1)), Some(b))),
            ];
            (op == read).then(|| Arc::new(Start::defined(of)))
        })));
        e.evaluate(n).expect("evaluates");
        assert_eq!(e.output(r), Some(v.bool(x > 0)), "{x} -j{n}");
        assert_eq!(e.output(mid), Some(v.bool(true)), "{x} -j{n}: put right too late");
        if x > 0 {
            assert_eq!(runs.load(Ordering::SeqCst), 1, "-j{n}: a right start");
        }
        assert_eq!(e.unheld(), Vec::<String>::new(), "{x} -j{n}");
        assert!(e.check_invariants().is_empty(), "{x} -j{n}");
    }
}

/// A run whose start names a node not placed yet goes again as that node is,
/// not when the front comes.
#[test]
fn a_run_lost_on_a_node_to_come_goes_again_as_it_is_placed() {
    let doc = |e: &Engine, told: &Told| -> (OpId, Vec<NodeId>) {
        let slow = told.slow(e);
        let own = e.register(Arc::new(Fun("own", |cx: &mut Ctx<'_>| {
            let (f, me) = (cx.values().field("who"), cx.node().raw().cast_signed());
            let me = cx.values().int(me);
            cx.define(f, me);
            Ok(me)
        })));
        let t = told.clone();
        let place = e.register(Arc::new(Fun("place", move |cx: &mut Ctx<'_>| {
            until(cx, || t.said(0))?;
            std::thread::sleep(std::time::Duration::from_millis(20));
            cx.child(own, vec![]);
            Ok(ValueId::UNIT)
        })));
        let t = told.clone();
        let read = e.register(Arc::new(Fun("read", move |cx: &mut Ctx<'_>| {
            t.say(0);
            let f = cx.values().field("who");
            let x = cx.read(f)?.and_then(|x| cx.values().as_int(x));
            let Some(x) = x else { return Ok(ValueId::UNIT) };
            let made = cx.read_at(f, At::AfterOwn(NodeId::from_raw(x.cast_unsigned())))?;
            if let FieldAt::Def(..) = made {
                t.say(1);
            }
            Ok(cx.values().int(x))
        })));
        let u = e.new_unit();
        let at = Told::push(e, u, vec![(place, vec![]), (slow, vec![]), (read, vec![])]);
        (read, at)
    };
    for n in [4, 8] {
        let first = Engine::new();
        let (_, at) = doc(&first, &Told::default());
        first.evaluate(4).expect("evaluates");
        let who = first.children(at[0])[0];
        let (ids, count) = first.ids_out();
        let (e, told) = (Engine::new(), Told::default());
        e.set_ids(&ids, count);
        let (read, at) = doc(&e, &told);
        e.set_starts(Arc::new(Says(move |e: &Engine, _: NodeId, op: OpId, _: &[ValueId]| {
            let v = e.values();
            let x = Some(v.int(who.raw().cast_signed()));
            (op == read).then(|| Arc::new(Start::defined([(v.field("who"), (x, Some(who)))])))
        })));
        e.evaluate(n).expect("evaluates");
        assert_eq!(e.children(at[0]), [who], "-j{n}");
        assert_eq!(
            e.output(at[1]),
            Some(e.values().bool(true)),
            "-j{n}: gone again too late"
        );
        assert_eq!(e.output(at[2]), Some(e.values().int(who.raw().cast_signed())), "-j{n}");
        assert!(e.check_invariants().is_empty(), "-j{n}");
    }
}

/// A start names a node that its placer places at first and, once another node has
/// defined what it reads, no more: gone, it defines nothing, and the reader is put
/// right by the definer before it, whatever is at work between the two. (It was
/// waited for, found gone, and waited for again, for as long as the front did not
/// come: where that waited for all to be quiet, the evaluation never ended.)
#[test]
fn a_start_that_names_a_node_gone_since_is_put_right() {
    let doc = |e: &Engine, told: &Told, g: &str| -> (OpId, OpId, Vec<NodeId>) {
        let (late, slow, done) = (told.set(e, true), told.slow(e), told.done(e));
        let def = e.register(Arc::new(Fun("def", |cx: &mut Ctx<'_>| {
            let (f, x) = (Field(cx.args()[0]), cx.args()[1]);
            cx.define(f, x);
            Ok(x)
        })));
        let place = e.register(Arc::new(Fun("place", move |cx: &mut Ctx<'_>| {
            let v = cx.values();
            let (f, one) = (v.field("f").0, v.int(1));
            if cx.read(v.field("g"))?.is_none() {
                cx.child(def, vec![f, one]);
            }
            Ok(ValueId::UNIT)
        })));
        let t = told.clone();
        let read = e.register(Arc::new(Fun("read", move |cx: &mut Ctx<'_>| {
            t.say(0);
            let v = cx.values();
            let x = cx.read(v.field("f"))?.unwrap_or(ValueId::UNIT);
            cx.define(v.field("done"), x);
            if x == v.int(2) {
                t.say(1);
            }
            Ok(x)
        })));
        let (u, v) = (e.new_unit(), e.values());
        let two = vec![v.field("f").0, v.int(2)];
        let g = vec![v.field(g).0, v.int(0)];
        let mut nodes = vec![(def, two), (late, g), (place, vec![])];
        nodes.extend([slow, read, done].map(|op| (op, vec![])));
        let at = Told::push(e, u, nodes);
        (place, read, at)
    };
    for n in [4, 8] {
        let first = Engine::new();
        let (_, _, at) = doc(&first, &Told::default(), "other");
        first.evaluate(4).expect("evaluates");
        let gone = first.children(at[2])[0];
        let (ids, count) = first.ids_out();
        let (e, told) = (Arc::new(Engine::new()), Told::default());
        e.set_ids(&ids, count);
        let (place, read, at) = doc(&e, &told, "g");
        e.set_starts(Arc::new(Says(move |e: &Engine, _: NodeId, op: OpId, _: &[ValueId]| {
            let v = e.values();
            let says = if op == place {
                (v.field("g"), (None, None))
            } else {
                (v.field("f"), (Some(v.int(1)), Some(gone)))
            };
            (op == place || op == read).then(|| Arc::new(Start::defined([says])))
        })));
        let (tx, rx) = std::sync::mpsc::channel();
        let e2 = e.clone();
        let t = std::thread::spawn(move || {
            e2.evaluate(n).expect("evaluates");
            let _ = tx.send(());
        });
        rx.recv_timeout(std::time::Duration::from_secs(60)).expect("ends");
        t.join().expect("evaluates");
        assert!(e.children(at[2]).is_empty(), "-j{n}");
        assert_eq!(e.output(at[4]), Some(e.values().int(2)), "-j{n}");
        assert_eq!(
            e.output(at[3]),
            Some(e.values().bool(true)),
            "-j{n}: put right too late"
        );
        assert_eq!(e.unheld(), Vec::<String>::new(), "-j{n}");
        assert!(e.check_invariants().is_empty(), "-j{n}");
    }
}

/// A read its node's start says nothing of is answered by what the node before
/// it that is to run yet left in the earlier build: right, the reader runs once;
/// wrong, it is caught.
#[test]
fn a_read_its_start_lacks_is_foreseen() {
    struct Left(OpId, Field, [(Option<ValueId>, Option<NodeId>); 1]);
    impl Starts for Left {
        fn start(&self, _: &Engine, _: NodeId, op: OpId, _: &[ValueId]) -> Option<Arc<Start>> {
            (op == self.0).then(|| Arc::new(Start::defined([])))
        }

        fn left(&self, _: &Engine, f: Field) -> &[(Option<ValueId>, Option<NodeId>)] {
            if f == self.1 { &self.2 } else { &[] }
        }
    }
    for (n, said) in [(4, 2), (4, 3), (8, 2), (8, 3)] {
        let (e, told) = (Engine::new(), Told::default());
        let set = told.set(&e, false);
        let (t, runs) = (told.clone(), Arc::new(AtomicU64::new(0)));
        let ran = runs.clone();
        let read = e.register(Arc::new(Fun("read", move |cx: &mut Ctx<'_>| {
            ran.fetch_add(1, Ordering::SeqCst);
            let f = cx.values().field("f");
            let x = cx.read(f)?.unwrap_or(ValueId::UNIT);
            t.say(0);
            Ok(x)
        })));
        let (u, v) = (e.new_unit(), e.values());
        let at = Told::push(&e, u, vec![(set, vec![v.field("f").0, v.int(2)]), (read, vec![])]);
        e.set_starts(Arc::new(Left(read, v.field("f"), [(Some(v.int(said)), Some(at[0]))])));
        e.evaluate(n).expect("evaluates");
        assert_eq!(e.output(at[1]), Some(v.int(2)), "{said} -j{n}");
        let want = if said == 2 { 1 } else { 2 };
        assert_eq!(runs.load(Ordering::SeqCst), want, "{said} -j{n}");
        assert_eq!(e.unheld(), Vec::<String>::new(), "{said} -j{n}");
        assert!(e.check_invariants().is_empty(), "{said} -j{n}");
    }
}

/// A reader whose start says what a node left of a field, and another node that
/// defines it moved in between since: it takes what that one left, and runs
/// once.
#[test]
fn a_start_in_a_text_moved_about_takes_the_nearer_definer() {
    struct Moved(OpId, Field, Vec<(Option<ValueId>, Option<NodeId>)>, Field, NodeId);
    impl Starts for Moved {
        fn start(&self, e: &Engine, _: NodeId, op: OpId, _: &[ValueId]) -> Option<Arc<Start>> {
            // (another field's definer is behind the reader now: how the engine
            // knows the text was moved about)
            let gone = (self.3, (Some(e.values().int(9)), Some(self.4)));
            (op == self.0).then(|| Arc::new(Start::defined([(self.1, self.2[0]), gone])))
        }

        fn left(&self, _: &Engine, f: Field) -> &[(Option<ValueId>, Option<NodeId>)] {
            if f == self.1 { &self.2 } else { &[] }
        }
    }
    let doc = |e: &Engine, told: &Told, runs: &Arc<AtomicU64>, order: &[usize]| {
        let set = told.set(e, false);
        let (t, ran) = (told.clone(), runs.clone());
        let read = e.register(Arc::new(Fun("read", move |cx: &mut Ctx<'_>| {
            ran.fetch_add(1, Ordering::SeqCst);
            let v = cx.values();
            let (g, f) = (v.field("g"), v.field("f"));
            cx.read(g)?;
            let x = cx.read(f)?.unwrap_or(ValueId::UNIT);
            t.say(0);
            Ok(x)
        })));
        let (u, v) = (e.new_unit(), e.values());
        let all = [
            (set, vec![v.field("f").0, v.int(1)]),
            (set, vec![v.field("g").0, v.int(9)]),
            (read, vec![]),
            (set, vec![v.field("f").0, v.int(2)]),
        ];
        let at = Told::push(e, u, order.iter().map(|&i| all[i].clone()).collect());
        (read, at)
    };
    for n in [4, 8] {
        let first = Engine::new();
        let runs = Arc::new(AtomicU64::new(0));
        let (_, was) = doc(&first, &Told::default(), &runs, &[0, 1, 2, 3]);
        first.evaluate(4).expect("evaluates");
        assert_eq!(first.output(was[2]), Some(first.values().int(1)));
        let (ids, count) = first.ids_out();
        let (e, told, runs) = (Engine::new(), Told::default(), Arc::new(AtomicU64::new(0)));
        e.set_ids(&ids, count);
        let (read, at) = doc(&e, &told, &runs, &[0, 3, 2, 1]);
        assert_eq!(
            [at[0], at[1], at[2], at[3]],
            [was[0], was[3], was[2], was[1]],
            "-j{n}: the same nodes, moved"
        );
        let v = e.values();
        let left = vec![(Some(v.int(1)), Some(at[0])), (Some(v.int(2)), Some(at[1]))];
        e.set_starts(Arc::new(Moved(read, v.field("f"), left, v.field("g"), at[3])));
        e.evaluate(n).expect("evaluates");
        assert_eq!(e.output(at[2]), Some(v.int(2)), "-j{n}");
        assert_eq!(runs.load(Ordering::SeqCst), 1, "-j{n}");
        assert!(e.check_invariants().is_empty(), "-j{n}");
        assert_eq!(e.unheld(), Vec::<String>::new(), "-j{n}");
    }
}
