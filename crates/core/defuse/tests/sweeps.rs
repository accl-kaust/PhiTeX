//! The sweep of the readers' index left to the client in an edit
//! (`Limits::sweep_later`).

use std::sync::Arc;

use phitex_defuse::{Ctx, Engine, Field, Limits, Operation, Stop, ValueId};

/// `[f, x]`: defines f := x.
struct Def;

impl Operation for Def {
    fn name(&self) -> &'static str {
        "def"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let a = cx.args().to_vec();
        cx.define(Field(a[0]), a[1]);
        Ok(a[1])
    }
}

const FIELDS: i64 = 400;

/// `[r, n]`: reads `r`, then the `FIELDS` fields numbered from it: their sum.
struct Many;

impl Operation for Many {
    fn name(&self) -> &'static str {
        "many"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let v = cx.values();
        let a = cx.args().to_vec();
        let from = cx.read(Field(a[0]))?.and_then(|x| v.as_int(x)).unwrap_or(0);
        let mut sum = 0;
        for i in 0..FIELDS {
            let f = v.field(&format!("x{}", from * FIELDS + i));
            sum += cx.read(f)?.and_then(|x| v.as_int(x)).unwrap_or(1);
        }
        Ok(v.int(from * 1000 + sum))
    }
}

/// An edit's evaluation leaves the sweep, the client's call makes it, and
/// what either leaves gives the same: every reader of other fields than
/// before runs again for them and not for those it left.
#[test]
fn an_edits_sweep_is_the_clients() {
    for later in [false, true] {
        let e = Engine::new();
        e.set_limits(Limits {
            sweep_later: later,
            ..Limits::default()
        });
        let v = e.values();
        let (def, many) = (e.register(Arc::new(Def)), e.register(Arc::new(Many)));
        let u = e.new_unit();
        let r = v.field("r");
        let d = e.push(u, def, vec![r.0, v.int(0)]);
        let n: Vec<_> = (0..100).map(|i| e.push(u, many, vec![r.0, v.int(i)])).collect();
        e.evaluate(4).unwrap();
        let mut swept = 0;
        for k in 1..4 {
            e.replace(d, def, vec![r.0, v.int(k)]);
            swept += e.evaluate(4).unwrap().readers_swept;
            for &x in &n {
                assert_eq!(e.output(x).and_then(|x| v.as_int(x)), Some(k * 1000 + FIELDS));
            }
        }
        assert_eq!(swept == 0, later, "{swept} swept in the edits");
        assert_eq!(e.sweep() > 0, later, "what the client's sweep dropped");
        assert_eq!(e.sweep(), 0);
        e.replace(d, def, vec![r.0, v.int(1)]);
        e.evaluate(4).unwrap();
        assert_eq!(e.output(n[7]).and_then(|x| v.as_int(x)), Some(1000 + FIELDS));
        assert!(e.check_invariants().is_empty(), "{:?}", e.check_invariants());
    }
}

/// A client that is never idle: the index grows to a bound, where an
/// edit's evaluation sweeps it itself. And one always called away sweeps a
/// segment at a time, going on where it left off.
#[test]
fn an_index_no_one_sweeps_is_bounded() {
    let e = Engine::new();
    e.set_limits(Limits {
        sweep_later: true,
        ..Limits::default()
    });
    let v = e.values();
    let (def, many) = (e.register(Arc::new(Def)), e.register(Arc::new(Many)));
    let u = e.new_unit();
    let r = v.field("r");
    let d = e.push(u, def, vec![r.0, v.int(0)]);
    for i in 0..100 {
        e.push(u, many, vec![r.0, v.int(i)]);
    }
    e.evaluate(4).unwrap();
    let first = e.reader_records().0;
    // (40 000 reads replaced an edit, eight times 65 536 the bound)
    let (mut swept, mut most) = (0, 0);
    for k in 1..60 {
        e.replace(d, def, vec![r.0, v.int(k)]);
        swept += u32::from(e.evaluate(4).unwrap().readers_swept > 0);
        most = most.max(e.reader_records().0);
        // (called away at once: nothing is swept)
        assert_eq!(e.sweep_while(&mut |_| false), 0);
    }
    assert!((2..12).contains(&swept), "{swept} of 59 edits swept");
    assert!(most <= 20 * first, "{most} readers filed, {first} at first");
}

/// A sweep stopped at any record goes on from there, and what it leaves is
/// what one made whole leaves.
#[test]
fn a_sweep_stopped_anywhere_goes_on() {
    let made = |stopped: bool| {
        let e = Engine::new();
        e.set_limits(Limits {
            sweep_later: true,
            ..Limits::default()
        });
        let v = e.values();
        let (def, many) = (e.register(Arc::new(Def)), e.register(Arc::new(Many)));
        let u = e.new_unit();
        let r = v.field("r");
        let d = e.push(u, def, vec![r.0, v.int(0)]);
        for i in 0..100 {
            e.push(u, many, vec![r.0, v.int(i)]);
        }
        e.evaluate(4).unwrap();
        for k in 1..4 {
            e.replace(d, def, vec![r.0, v.int(k)]);
            e.evaluate(4).unwrap();
        }
        assert!(e.sweep_due());
        let (mut dropped, mut stops) = (0, 0);
        while e.sweep_due() {
            let mut asked = 0;
            dropped += e.sweep_while(&mut |_| {
                asked += 1;
                !stopped || asked <= stops
            });
            stops += 1;
            assert!(stops < 10_000, "a sweep stopped never ends");
        }
        assert!(e.check_invariants().is_empty(), "{:?}", e.check_invariants());
        (dropped, e.reader_records(), stops)
    };
    let whole = made(false);
    assert_eq!(whole.2, 1);
    // (at its first look, its second, and so on)
    let parts = made(true);
    assert!(parts.2 > 10, "stopped {} times", parts.2);
    assert_eq!((whole.0, whole.1), (parts.0, parts.1));
}
