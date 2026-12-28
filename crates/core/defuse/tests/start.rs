//! Predicted start states (`Engine::set_starts`, docs/spec-settled-checks.md):
//! a right one never runs its reader again, a wrong one is always caught,
//! and starts that rest on one another end, at any thread count.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use phitex_defuse::{
    At, Cause, Ctx, Engine, Field, FieldAt, NodeId, NodeState, OpId, Operation, Start, Stop, ValueId, Values,
};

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
    t.eng.set_starts(Box::new(p), Vec::new());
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
                t.eng.set_starts(Box::new(p), Vec::new());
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
            t.eng.set_starts(Box::new(|_, _, _, _| None), Vec::new());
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
            t.eng.set_starts(Box::new(p), Vec::new());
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
            t.eng.set_starts(Box::new(p), Vec::new());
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

/// `[f, args...]`: once `f` has a last definition, places a node of its
/// operation with `args`.
struct PlaceLater(OpId);

impl Operation for PlaceLater {
    fn name(&self) -> &'static str {
        "place-later"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let a = cx.args().to_vec();
        if let FieldAt::Def(..) = cx.read_at(Field(a[0]), At::Final)? {
            cx.child(self.0, a[1..].to_vec());
        }
        Ok(ValueId::UNIT)
    }
}

/// A node placed where the front has gone by is given no start: all before it
/// has committed, and only a quiet point would check one, each long run after
/// it held until then (Grail's pictures in the second pass, behind a rest
/// placed in it, 0.9 s).
#[test]
fn a_node_placed_behind_the_front_has_no_start() {
    for n in THREADS {
        let t = text(5, 0, 1, 0);
        let v = t.eng.values();
        let place = t.eng.register(Arc::new(PlaceLater(t.id)));
        let (f, g) = (v.field("f").0, v.field("g").0);
        t.eng.push(t.eng.new_unit(), place, vec![f, v.int(999), v.int(10), g]);
        let u = t.eng.new_unit();
        t.eng.push(u, t.id, vec![v.int(1), v.int(500), f]);
        let given = |e: &Engine, _: NodeId, _: OpId, a: &[ValueId]| {
            (a.first().and_then(|&x| e.values().as_int(x)) == Some(999)).then(|| Arc::new(Start::new([])))
        };
        t.eng.set_starts(Box::new(given), Vec::new());
        t.eng.evaluate(n).expect("evaluates");
        assert_eq!(
            t.op.runs.load(Ordering::SeqCst),
            2,
            "-j{n}: the child was placed and ran"
        );
        assert_eq!(t.eng.starts_checked().0, 0, "-j{n}");
        assert!(t.eng.check_invariants().is_empty(), "-j{n}");
    }
}

/// The text a guide has yet to come to waits for what it says: behind a long
/// first node a chain of pieces runs once each, on the guide's values. Run
/// before it, each ran on what the text before it had not made yet, and again.
#[test]
fn the_text_waits_for_its_guide() {
    const PIECES: usize = 60;
    for n in [2, 4, 8, 16] {
        let t = text(7, 0, 1, 0);
        let v = t.eng.values();
        let u = t.eng.new_unit();
        let (f, slow) = (v.field("f").0, v.field("slow").0);
        t.eng.push(u, t.id, vec![v.int(-1), v.int(3_000_000), slow]);
        let made = |i: usize, x: u64| {
            let mut h = mix(i as u64, x);
            for j in 0..200 {
                h = mix(h, j);
            }
            h >> 1
        };
        // (what `f` holds where each piece begins, none at the first)
        let mut at = vec![None];
        for i in 0..PIECES {
            at.push(Some(made(i, at[i].unwrap_or(u64::MAX))));
        }
        let index = |i: usize| i64::try_from(i).expect("small");
        let pieces: Vec<NodeId> = (0..PIECES)
            .map(|i| t.eng.push(u, t.id, vec![v.int(index(i)), v.int(200), f, f]))
            .collect();
        let said = at.clone();
        t.eng.set_guide(
            &pieces,
            Box::new(|_, _| true),
            Box::new(|_, _| None),
            Box::new(move |g| {
                for (k, x) in (0u32..).zip(&said[..PIECES]) {
                    g.piece(k, &[(Field(f), x.map(|x| g.eng.values().int(x.cast_signed())))]);
                }
            }),
        );
        t.eng.evaluate(n).expect("evaluates");
        for (i, &p) in pieces.iter().enumerate() {
            let x = t.eng.output(p).and_then(|x| t.eng.values().as_int(x));
            assert_eq!(x.map(i64::cast_unsigned), at[i + 1], "piece {i} -j{n}");
        }
        assert_eq!(t.op.runs.load(Ordering::SeqCst), PIECES as u64 + 1, "-j{n}");
        assert!(t.eng.check_invariants().is_empty(), "-j{n}");
    }
}

/// A guide wrong of one field at every piece: the first of them found so
/// strike it off, and what the starts made before then answered of it is asked
/// of the line all the same (left unasked, the pieces after the third kept the
/// guide's value; amsldoc at -j16, 13 nodes in 1 build of 12).
#[test]
fn a_field_struck_off_is_asked_where_it_was_answered() {
    const PIECES: usize = 60;
    for n in [2, 4, 8, 16] {
        let t = text(7, 0, 1, 0);
        let v = t.eng.values();
        let u = t.eng.new_unit();
        let f = v.field("f").0;
        let first = t.eng.push(u, t.id, vec![v.int(-1), v.int(3_000_000), f]);
        let index = |i: usize| i64::try_from(i).expect("small");
        let pieces: Vec<NodeId> = (0..PIECES)
            .map(|i| {
                let out = v.field(&format!("o{i}")).0;
                t.eng.push(u, t.id, vec![v.int(index(i)), v.int(0), out, f])
            })
            .collect();
        t.eng.set_guide(
            &pieces,
            Box::new(|_, _| true),
            Box::new(|_, _| None),
            Box::new(move |g| {
                for k in 0..60 {
                    g.piece(k, &[(Field(f), Some(g.eng.values().int(5)))]);
                }
            }),
        );
        t.eng.evaluate(n).expect("evaluates");
        let int = |x: NodeId| t.eng.output(x).and_then(|x| t.eng.values().as_int(x));
        let x = int(first).expect("made").cast_unsigned();
        for (i, &p) in pieces.iter().enumerate() {
            let want = (mix(i as u64, x) >> 1).cast_signed();
            assert_eq!(int(p), Some(want), "piece {i} -j{n}");
        }
        assert!(t.eng.check_invariants().is_empty(), "-j{n}");
    }
}

/// A node on a wrong start, refuted and at work again: one that runs for the
/// first time meanwhile and reads what it defined waits for the new run (read
/// as it stood, floats2col's routines ran on it, and again after it).
#[test]
fn what_a_refuted_start_made_is_waited_for() {
    for n in [4, 8, 16] {
        let mut met = 0;
        for _ in 0..10 {
            let t = text(7, 0, 1, 0);
            let v = t.eng.values();
            let u = t.eng.new_unit();
            let (f, g, o) = (v.field("f").0, v.field("g").0, v.field("o").0);
            // (a guide begins once the text before its first piece is made)
            let z = t.eng.push(u, t.id, vec![v.int(-2), v.int(0), v.field("z").0]);
            let slow = t.eng.push(u, t.id, vec![v.int(-1), v.int(20_000_000), f]);
            let a = t.eng.push(u, t.id, vec![v.int(1), v.int(10_000_000), g, f]);
            let b = t.eng.push(u, t.id, vec![v.int(2), v.int(0), o, g]);
            let runs = |op: &Mix, x: NodeId| op.ran.lock().expect("none panics").iter().filter(|&&y| y == x).count();
            let (op, again) = (t.op.clone(), Arc::new(std::sync::atomic::AtomicBool::new(false)));
            let seen = again.clone();
            t.eng.set_guide(
                &[z, slow, a, b],
                Box::new(move |_, x| x != Field(g)),
                Box::new(|_, _| None),
                // (`a`'s start, wrong; none for `b`, let go as the guide
                // ends: with `a` at work once more since what it read was
                // made. Not for ever, a run of it may have come before)
                Box::new(move |cx| {
                    cx.piece(0, &[]);
                    cx.piece(1, &[]);
                    cx.piece(2, &[(Field(f), Some(cx.eng.values().int(5)))]);
                    let t0 = std::time::Instant::now();
                    let late = || t0.elapsed().as_secs() >= 1;
                    while cx.eng.output(slow).is_none() && !late() {
                        std::thread::yield_now();
                    }
                    let k = runs(&op, a);
                    while runs(&op, a) == k && !late() {
                        std::thread::yield_now();
                    }
                    seen.store(!late() && runs(&op, b) == 0, Ordering::SeqCst);
                }),
            );
            t.eng.evaluate(n).expect("evaluates");
            assert!(t.eng.check_invariants().is_empty(), "-j{n}");
            if again.load(Ordering::SeqCst) {
                met += 1;
                assert_eq!(runs(&t.op, b), 1, "-j{n}: {:?}", t.op.ran.lock().expect("none panics"));
            }
        }
        assert!(met > 0, "-j{n}: no start refuted with the other still to run");
    }
}

/// A guide that ends with nothing said: the text held for it runs, each node
/// as with none, and no guess is taken for starts being given.
#[test]
fn a_guide_that_says_nothing_lets_the_text_go() {
    const PIECES: usize = 60;
    let made = |i: usize, x: u64| {
        let mut h = mix(i as u64, x);
        for j in 0..200 {
            h = mix(h, j);
        }
        h >> 1
    };
    for n in [2, 8] {
        let t = text(7, 0, 1, 0);
        let v = t.eng.values();
        let u = t.eng.new_unit();
        let f = v.field("f").0;
        let mut want = Vec::new();
        let mut x = u64::MAX;
        for i in 0..PIECES {
            x = made(i, x);
            want.push(x);
        }
        let index = |i: usize| i64::try_from(i).expect("small");
        let pieces: Vec<NodeId> = (0..PIECES)
            .map(|i| t.eng.push(u, t.id, vec![v.int(index(i)), v.int(200), f, f]))
            .collect();
        t.eng
            .set_guide(&pieces, Box::new(|_, _| true), Box::new(|_, _| None), Box::new(|_| {}));
        t.eng.evaluate(n).expect("evaluates");
        for (i, &p) in pieces.iter().enumerate() {
            let x = t.eng.output(p).and_then(|x| t.eng.values().as_int(x));
            assert_eq!(x.map(i64::cast_unsigned), Some(want[i]), "piece {i} -j{n}");
        }
        assert!(t.eng.check_invariants().is_empty(), "-j{n}");
    }
}
