//! A names read (`Ctx::read_names`): whether each field a list names
//! passes. The list growing by a name that passes leaves the reader
//! standing; one that does not asks it again, and so does a later change of
//! a name's own field, one the reader never saw too.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use phitex_defuse::{Ctx, Engine, Field, NodeId, OpId, Operation, ProjId, Stop, ValueId};

/// `[name, x]`: defines field `name` = x.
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

/// Reads whether every name of "list" but "a" passes; counts its runs.
struct Names {
    runs: AtomicU64,
    list: ProjId,
    class: ProjId,
}

impl Operation for Names {
    fn name(&self) -> &'static str {
        "names"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        self.runs.fetch_add(1, Ordering::Relaxed);
        let v = cx.values();
        let x = cx.read_names(v.field("list"), self.list, 0, &[v.field("a")], &[v.field("mine")], self.class)?;
        Ok(v.bool(x == Some(true)))
    }
}

struct Doc {
    e: Engine,
    def: OpId,
    reader: Arc<Names>,
    list: NodeId,
    b: NodeId,
    r: NodeId,
    first: u64,
}

fn doc(threads: usize) -> Doc {
    let e = Engine::new();
    let v = e.values();
    let list = e.register_projection(Arc::new(|x, v| v.list(vec![x])));
    let class = e.register_projection(Arc::new(|x, _| x));
    let def = e.register(Arc::new(Def));
    let reader = Arc::new(Names {
        runs: AtomicU64::new(0),
        list,
        class,
    });
    let rd = e.register(reader.clone());
    let u = e.new_unit();
    let b = e.push(u, def, vec![v.str("b"), v.int(1)]);
    let list = e.push(u, def, vec![v.str("list"), v.list(vec![v.str("a")])]);
    let r = e.push(u, rd, vec![]);
    e.evaluate(threads).unwrap();
    assert_eq!(e.output(r), Some(v.bool(true)));
    let first = reader.runs.load(Ordering::Relaxed);
    Doc {
        e,
        def,
        reader,
        list,
        b,
        r,
        first,
    }
}

impl Doc {
    fn set(&self, node: NodeId, name: &str, x: ValueId) {
        self.e.replace(node, self.def, vec![self.e.values().str(name), x]);
    }

    fn names(&self, xs: &[&str]) {
        let v = self.e.values();
        self.set(self.list, "list", v.list(xs.iter().map(|x| v.str(x)).collect()));
    }

    /// The reader's answer, and its runs since the first evaluation.
    fn eval(&self, threads: usize) -> (bool, u64) {
        let r = self.e.evaluate(threads).unwrap();
        assert_eq!(self.e.check_invariants(), Vec::<String>::new(), "{r:?}");
        let x = self.e.output(self.r) == Some(self.e.values().bool(true));
        (x, self.reader.runs.load(Ordering::Relaxed) - self.first)
    }
}

#[test]
fn a_list_grown_by_a_name_that_passes_leaves_the_reader_standing() {
    for threads in [1, 4] {
        let d = doc(threads);
        d.names(&["a", "b"]);
        assert_eq!(d.eval(threads), (true, 0), "threads {threads}");
        // (the new name's field changes: passing still, then not)
        d.set(d.b, "b", d.e.values().int(2));
        assert_eq!(d.eval(threads), (true, 0), "threads {threads}");
        d.set(d.b, "b", d.e.values().int(-1));
        assert_eq!(d.eval(threads), (false, 1), "threads {threads}");
        // (and it goes from the list)
        d.names(&["a"]);
        assert_eq!(d.eval(threads), (true, 2), "threads {threads}");
    }
}

#[test]
fn a_name_with_no_value_does_not_pass() {
    for threads in [1, 4] {
        let d = doc(threads);
        d.names(&["a", "c"]);
        assert_eq!(d.eval(threads), (false, 1), "threads {threads}");
    }
}

/// A name the reader has bound itself to what does not pass, whatever
/// reaches it.
#[test]
fn a_name_of_the_readers_own_does_not_pass() {
    for threads in [1, 4] {
        let d = doc(threads);
        d.set(d.b, "mine", d.e.values().int(1));
        assert_eq!(d.eval(threads), (true, 0), "threads {threads}");
        d.names(&["a", "mine"]);
        assert_eq!(d.eval(threads), (false, 1), "threads {threads}");
        d.names(&["a"]);
        assert_eq!(d.eval(threads), (true, 2), "threads {threads}");
    }
}
