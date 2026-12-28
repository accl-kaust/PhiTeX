//! A node that reads what the settling layer makes for it of the text
//! before it (`Operation::waits_for_input`, a page's routine) runs again in
//! an edit once that is made, not on what stood there before, and waits
//! for no node that may be waiting for it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use std::time::{Duration, Instant};

use phitex_defuse::{At, Ctx, Engine, Field, FieldAt, NodeId, OpId, Operation, Stop, ValueId, Values};

/// `[f, v]`: defines f = v.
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

fn int(cx: &mut Ctx<'_>, f: ValueId) -> Result<i64, Stop> {
    let v = cx.values();
    Ok(cx.read(Field(f))?.and_then(|x| v.as_int(x)).unwrap_or(0))
}

fn pass(cx: &mut Ctx<'_>, ms: u64) -> Result<(), Stop> {
    let t = Instant::now();
    while t.elapsed() < Duration::from_millis(ms) {
        std::thread::sleep(Duration::from_millis(1));
        cx.tick(1)?;
    }
    Ok(())
}

/// `[x, y, ms]`: y = x and x contributed to "items", after `ms`.
struct Text;

impl Operation for Text {
    fn name(&self) -> &'static str {
        "text"
    }
    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let a = cx.args().to_vec();
        let n = int(cx, a[0])?;
        let ms = cx.values().as_int(a[2]).unwrap_or(0).unsigned_abs();
        pass(cx, ms)?;
        let v = cx.values();
        let (n, f) = (v.int(n), v.field("items"));
        cx.define(Field(a[1]), n);
        cx.contribute(f, n);
        Ok(n)
    }
}

/// `[after, mark]`: the layer: "page" = the sum of "items", and a routine
/// for it placed after node `after`, where its frontier stands.
struct Layer(OpId);

impl Operation for Layer {
    fn name(&self) -> &'static str {
        "layer"
    }
    fn works_at_frontier(&self) -> bool {
        true
    }
    fn settles_at_quiet(&self) -> bool {
        true
    }
    fn contributes(&self, _: &[ValueId], _: &Values, _: Field) -> bool {
        false
    }
    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let v = cx.values();
        let a = cx.args().to_vec();
        let s = cx.fold(v.field("items"), None, None)?;
        let n: i64 = v.seq_to_vec(s).iter().filter_map(|&x| v.as_int(x)).sum();
        pass(cx, 5)?;
        let at = NodeId::from_raw(v.as_int(a[0]).unwrap_or(0).unsigned_abs());
        cx.define(v.field("page"), v.int(n));
        cx.follow_after(at, self.0, vec![a[1]]);
        cx.set_frontier(Some(at));
        Ok(v.int(n))
    }
}

/// `[mark]`: 1000 mark + page.
struct Routine(Arc<AtomicU32>);

impl Operation for Routine {
    fn name(&self) -> &'static str {
        "routine"
    }
    fn settles_at_quiet(&self) -> bool {
        true
    }
    fn waits_for_input(&self) -> bool {
        true
    }
    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        self.0.fetch_add(1, SeqCst);
        let v = cx.values();
        let mark = cx.args()[0];
        let page = match cx.read_at(v.field("page"), At::End(cx.unit()))? {
            FieldAt::Def(x, _) => v.as_int(x).unwrap_or(0),
            _ => 0,
        };
        let n = 1000 * int(cx, mark)? + page;
        cx.define(v.field("out"), v.int(n));
        Ok(v.int(n))
    }
}

/// The mark moves at once, the page's text takes its time: the routine
/// runs once an edit, on its new page. `split`: the text that takes long
/// stands before the node the page fires after, else it is that node.
#[test]
fn a_routine_runs_once_its_page_is_made() {
    for split in [false, true] {
        let e = Engine::new();
        let v = e.values();
        let ran = Arc::new(AtomicU32::new(0));
        let (def, text) = (e.register(Arc::new(Def)), e.register(Arc::new(Text)));
        let routine = e.register(Arc::new(Routine(ran.clone())));
        let layer = e.register(Arc::new(Layer(routine)));
        let [x, mark, y, z] = ["x", "mark", "y", "z"].map(|n| v.field(n).0);
        let u = e.new_unit();
        let d = e.push(u, def, vec![x, v.int(1)]);
        e.push(u, text, vec![x, mark, v.int(0)]);
        let mut at = e.push(u, text, vec![x, y, v.int(25)]);
        if split {
            at = e.push(u, text, vec![x, z, v.int(0)]);
        }
        let l = e.push(u, layer, vec![v.int(i64::try_from(at.raw()).unwrap()), mark]);
        e.evaluate(4).unwrap();
        let k = if split { 3 } else { 2 };
        for n in 2..6 {
            ran.store(0, SeqCst);
            e.replace(d, def, vec![x, v.int(n)]);
            e.evaluate(4).unwrap();
            assert_eq!(e.output(l).and_then(|x| v.as_int(x)), Some(k * n));
            let out = e.defined_by_live(v.field("out")).last().and_then(|x| v.as_int(x.1));
            assert_eq!(out, Some(1000 * n + k * n), "split {split}, x = {n}");
            assert_eq!(ran.load(SeqCst), 1, "split {split}, x = {n}: the routine's runs");
        }
    }
}

#[derive(Default)]
struct Seen {
    /// The child has begun.
    begun: AtomicBool,
    /// The long text ended before it had.
    late: AtomicBool,
}

/// `[x]`: places a node that waits for its input and takes its output.
struct Placer(OpId);

impl Operation for Placer {
    fn name(&self) -> &'static str {
        "placer"
    }
    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let x = cx.args()[0];
        int(cx, x)?;
        pass(cx, 5)?;
        let i = cx.child(self.0, vec![x]);
        if cx.placed_pending(i) {
            return Err(cx.wait_for_placed(i));
        }
        Ok(cx.placed_output_or(i, ValueId::UNIT))
    }
}

/// `[x]`: x, by a node that waits for its input.
struct Child(Arc<Seen>);

impl Operation for Child {
    fn name(&self) -> &'static str {
        "child"
    }
    fn waits_for_input(&self) -> bool {
        true
    }
    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        self.0.begun.store(true, SeqCst);
        let x = cx.args()[0];
        let n = int(cx, x)?;
        Ok(cx.values().int(n))
    }
}

/// `[x]`: a text after them that runs until the child has begun.
struct Long(Arc<Seen>);

impl Operation for Long {
    fn name(&self) -> &'static str {
        "long"
    }
    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let x = cx.args()[0];
        int(cx, x)?;
        let t = Instant::now();
        while !self.0.begun.load(SeqCst) {
            if t.elapsed() > Duration::from_secs(3) {
                self.0.late.store(true, SeqCst);
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
            cx.tick(1)?;
        }
        Ok(ValueId::UNIT)
    }
}

/// A node that waits for its input, placed by one that takes its output:
/// both asked again, the placed one goes first. Waiting for its placer, it
/// and the placer sat until all other work was done.
#[test]
fn a_node_waits_for_no_placer_of_its_own() {
    let e = Engine::new();
    let v = e.values();
    let seen = Arc::new(Seen::default());
    let def = e.register(Arc::new(Def));
    let child = e.register(Arc::new(Child(seen.clone())));
    let placer = e.register(Arc::new(Placer(child)));
    let long = e.register(Arc::new(Long(seen.clone())));
    let x = v.field("x").0;
    let u = e.new_unit();
    let d = e.push(u, def, vec![x, v.int(1)]);
    let p = e.push(u, placer, vec![x]);
    e.push(u, long, vec![x]);
    e.evaluate(4).unwrap();
    for n in 2..6 {
        seen.begun.store(false, SeqCst);
        seen.late.store(false, SeqCst);
        e.replace(d, def, vec![x, v.int(n)]);
        e.evaluate(4).unwrap();
        assert_eq!(e.output(p).and_then(|x| v.as_int(x)), Some(n));
        assert!(
            !seen.late.load(SeqCst),
            "x = {n}: the placed node ran only once the text after it was done"
        );
    }
}

/// `[x, page]`: a page's text that is through at once: x to `page`.
struct Quick;

impl Operation for Quick {
    fn name(&self) -> &'static str {
        "quick"
    }
    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let a = cx.args().to_vec();
        let n = int(cx, a[0])?;
        let n = cx.values().int(n);
        cx.define(Field(a[1]), n);
        Ok(n)
    }
}

/// `[page]`: the second page's routine: it says that it has begun.
struct Second(Arc<Seen>);

impl Operation for Second {
    fn name(&self) -> &'static str {
        "second"
    }
    fn waits_for_input(&self) -> bool {
        true
    }
    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let page = cx.args()[0];
        let n = int(cx, page)?;
        if n > 0 {
            self.0.begun.store(true, SeqCst);
        }
        Ok(cx.values().int(n))
    }
}

/// Two pages, a routine after each one's text: the second's does not wait
/// for the first page's text, which runs until it has begun.
#[test]
fn a_routine_waits_for_no_page_before_its_own() {
    let e = Engine::new();
    let v = e.values();
    let seen = Arc::new(Seen::default());
    let (def, quick) = (e.register(Arc::new(Def)), e.register(Arc::new(Quick)));
    let long = e.register(Arc::new(Long(seen.clone())));
    let routine = e.register(Arc::new(Second(seen.clone())));
    let [x, one, two] = ["x", "one", "two"].map(|n| v.field(n).0);
    let u = e.new_unit();
    let d = e.push(u, def, vec![x, v.int(1)]);
    e.push(u, long, vec![x]);
    // (the first page's routine reads what never moves: it stands)
    e.push(u, routine, vec![one]);
    e.push(u, quick, vec![x, two]);
    let r = e.push(u, routine, vec![two]);
    e.evaluate(4).unwrap();
    for n in 2..6 {
        seen.begun.store(false, SeqCst);
        seen.late.store(false, SeqCst);
        e.replace(d, def, vec![x, v.int(n)]);
        e.evaluate(4).unwrap();
        assert_eq!(e.output(r).and_then(|x| v.as_int(x)), Some(n));
        assert!(
            !seen.late.load(SeqCst),
            "x = {n}: the second page's routine waited for the first page's text"
        );
    }
}
