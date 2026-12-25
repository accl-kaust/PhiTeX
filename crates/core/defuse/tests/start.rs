//! Predicted start states (`Engine::set_starts`, docs/spec-settled-checks.md):
//! a right one never runs its reader again, a wrong one is always caught,
//! and starts that rest on one another end, at any thread count.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use phitex_defuse::{Cause, Ctx, Engine, Field, NodeId, OpId, Operation, Start, Stop, ValueId, Values};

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
