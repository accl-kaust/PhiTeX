//! `Step::Within`: a reader that checked each element of a list it saw
//! stands while the list loses elements or keeps them, and is asked
//! again only when it gains one it never checked.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use phitex_defuse::{Ctx, Engine, Field, Locality, Operation, Step, Stop, ValueId};

/// `[f, x]`: defines f := x.
struct Def;

impl Operation for Def {
    fn name(&self) -> &'static str {
        "def"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        cx.define_with(Field(cx.args()[0]), cx.args()[1], Locality::Global);
        Ok(cx.args()[1])
    }
}

/// `[f, k]`: whether the list f holds is within list k; counts its runs.
struct Checker {
    runs: AtomicU64,
}

impl Operation for Checker {
    fn name(&self) -> &'static str {
        "checker"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        let p = cx.path(&[Step::Within(cx.args()[1])]);
        Ok(cx.read_path(Field(cx.args()[0]), p)?.unwrap_or(ValueId::UNIT))
    }
}

#[test]
fn a_reader_within_a_list_stands_while_it_shrinks() {
    for threads in [1, 4] {
        let e = Engine::new();
        let v = e.values();
        let def = e.register(Arc::new(Def));
        let c = Arc::new(Checker {
            runs: AtomicU64::new(0),
        });
        let checker = e.register(c.clone());
        let f = v.field("names");
        let (a, b, cc, d) = (v.str("a"), v.str("b"), v.str("c"), v.str("d"));
        let u = e.new_unit();
        let n = e.push(u, def, vec![f.0, v.list(vec![a, b])]);
        let r = e.push(u, checker, vec![f.0, v.list(vec![a, b, cc])]);
        e.evaluate(threads).unwrap();
        assert_eq!(e.output(r), Some(v.bool(true)));
        let r0 = c.runs.load(Ordering::SeqCst);
        // (an element gone, and the others in another order: within still)
        e.replace(n, def, vec![f.0, v.list(vec![b])]);
        let rep = e.evaluate(threads).unwrap();
        assert_eq!(c.runs.load(Ordering::SeqCst), r0, "-j{threads}: {rep:?}");
        e.replace(n, def, vec![f.0, v.list(vec![cc, a])]);
        let rep = e.evaluate(threads).unwrap();
        assert_eq!(c.runs.load(Ordering::SeqCst), r0, "-j{threads}: {rep:?}");
        // (an element it never checked: asked again)
        e.replace(n, def, vec![f.0, v.list(vec![a, d])]);
        let rep = e.evaluate(threads).unwrap();
        assert_eq!(c.runs.load(Ordering::SeqCst), r0 + 1, "-j{threads}: {rep:?}");
        assert_eq!(e.output(r), Some(v.bool(false)));
        assert!(e.check_invariants().is_empty());
    }
}

/// `[f, spec]`: whether the stretches in the first element of f's list
/// cover `spec`, and whether its second holds the place asked for; counts
/// its runs.
struct Place {
    runs: AtomicU64,
}

impl Operation for Place {
    fn name(&self) -> &'static str {
        "place"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        let v = cx.values();
        let (f, spec) = (Field(cx.args()[0]), cx.args()[1]);
        let n = v.with_list(spec, |s| s[1]).unwrap_or(ValueId::UNIT);
        let covers = cx.path(&[Step::Index(0), Step::Covers(spec)]);
        let holds = cx.path(&[Step::Index(1), Step::Holds(n)]);
        let a = cx.read_path(f, covers)?.unwrap_or(ValueId::UNIT);
        let b = cx.read_path(f, holds)?.unwrap_or(ValueId::UNIT);
        Ok(v.list(vec![a, b]))
    }
}

/// A reader that asks after one key at one place is asked again only when
/// that answer moves: not for another key, another place or a stretch of
/// its own that grows.
#[test]
fn a_reader_of_one_place_stands_while_the_others_move() {
    for threads in [1, 4] {
        let e = Engine::new();
        let v = e.values();
        let def = e.register(Arc::new(Def));
        let c = Arc::new(Place {
            runs: AtomicU64::new(0),
        });
        let place = e.register(c.clone());
        let f = v.field("used");
        let (x, y) = (v.str("x"), v.str("y"));
        let used = |spans: &[(ValueId, i64, i64)], ks: &[i64]| {
            let spans = spans.iter().flat_map(|&(k, a, b)| [k, v.int(a), v.int(b)]).collect();
            v.list(vec![v.list(spans), v.list(ks.iter().map(|&k| v.int(k)).collect())])
        };
        let u = e.new_unit();
        let n = e.push(u, def, vec![f.0, used(&[(x, 2, 4), (y, 1, 1)], &[1, 3])]);
        let r = e.push(u, place, vec![f.0, v.list(vec![x, v.int(3)])]);
        e.evaluate(threads).unwrap();
        let both = |a, b| Some(v.list(vec![v.bool(a), v.bool(b)]));
        assert_eq!(e.output(r), both(true, true));
        let r0 = c.runs.load(Ordering::SeqCst);
        for still in [
            used(&[(x, 2, 9), (y, 3, 3)], &[1, 3, 5]),
            used(&[(x, 0, 1), (x, 3, 3)], &[3]),
        ] {
            e.replace(n, def, vec![f.0, still]);
            let rep = e.evaluate(threads).unwrap();
            assert_eq!(c.runs.load(Ordering::SeqCst), r0, "-j{threads}: {rep:?}");
        }
        for (now, a, b) in [
            (used(&[(x, 4, 9), (y, 3, 3)], &[3]), false, true),
            (used(&[(x, 3, 9)], &[1, 5]), true, false),
        ] {
            e.replace(n, def, vec![f.0, now]);
            e.evaluate(threads).unwrap();
            assert_eq!(e.output(r), both(a, b));
        }
        assert_eq!(c.runs.load(Ordering::SeqCst), r0 + 2);
        assert!(e.check_invariants().is_empty());
    }
}

/// `[f, at]`: whether the definition of f that reaches node `at` reaches
/// here too, neither one's value looked at; counts its runs.
struct Same {
    runs: AtomicU64,
}

impl Operation for Same {
    fn name(&self) -> &'static str {
        "same"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        let v = cx.values();
        let (f, at) = (Field(cx.args()[0]), v.as_int(cx.args()[1]).unwrap_or(0));
        let at = phitex_defuse::NodeId::from_raw(at.unsigned_abs());
        let there = cx.def_site_at(f, phitex_defuse::At::Before(at))?;
        let here = cx.def_site(f)?;
        Ok(v.bool(there == Some(here)))
    }
}

/// A reader that asks only whether two places have one definition stands
/// while that definition's value moves, and is asked again when another is
/// made between the two, of the same value even, and when it goes.
#[test]
fn a_reader_of_a_definitions_place_stands_while_its_value_moves() {
    for threads in [1, 4] {
        let e = Engine::new();
        let v = e.values();
        let def = e.register(Arc::new(Def));
        let c = Arc::new(Same {
            runs: AtomicU64::new(0),
        });
        let same = e.register(c.clone());
        let (f, g) = (v.field("f"), v.field("g"));
        let u = e.new_unit();
        let first = e.push(u, def, vec![f.0, v.int(1)]);
        let at = e.push(u, def, vec![g.0, v.int(0)]);
        let between = e.push(u, def, vec![g.0, v.int(0)]);
        let at = v.int(i64::try_from(at.raw()).expect("an id"));
        let r = e.push(u, same, vec![f.0, at]);
        e.evaluate(threads).unwrap();
        assert_eq!(e.output(r), Some(v.bool(true)));
        let r0 = c.runs.load(Ordering::SeqCst);
        for n in 2..5 {
            e.replace(first, def, vec![f.0, v.int(n)]);
            let rep = e.evaluate(threads).unwrap();
            assert_eq!(c.runs.load(Ordering::SeqCst), r0, "-j{threads}: {rep:?}");
        }
        e.replace(between, def, vec![f.0, v.int(4)]);
        e.evaluate(threads).unwrap();
        assert_eq!(e.output(r), Some(v.bool(false)), "-j{threads}: made between, as it was");
        e.replace(between, def, vec![g.0, v.int(1)]);
        e.evaluate(threads).unwrap();
        assert_eq!(e.output(r), Some(v.bool(true)), "-j{threads}: gone again");
        assert!(e.check_invariants().is_empty());
    }
}
