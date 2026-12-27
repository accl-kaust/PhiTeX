//! Placements relocated, not remade (docs/spec-continuations.md §2.3): a
//! placement matched by (op, args) whose place moved keeps its node, its
//! record and its own placements; it runs again at the new place, and
//! the readers at the old place are re-asked.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use phitex_defuse::{Ctx, Engine, Field, NodeId, Operation, Stop, ValueId, Values};

/// `[name, x]`: defines `name` := x.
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

/// `[after_raw, key]`: places `Mark [key]` after the node `after_raw`
/// (a raw NodeId as an int) with `follow_after`; its text is edited to
/// move the place. Counts its runs.
struct Placer {
    runs: AtomicU64,
    mark: std::sync::Mutex<Option<phitex_defuse::OpId>>,
}

impl Operation for Placer {
    fn name(&self) -> &'static str {
        "placer"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        let v = cx.values();
        let after = NodeId::from_raw(v.as_int(cx.args()[0]).unwrap_or(0).unsigned_abs());
        let mark = self.mark.lock().unwrap().expect("the mark op");
        cx.follow_after(after, mark, vec![cx.args()[1]]);
        Ok(ValueId::UNIT)
    }
}

/// `[key]`: defines `m` := key and places a child `Def [c, key]`. Counts
/// its runs.
struct Mark {
    runs: AtomicU64,
    def: std::sync::Mutex<Option<phitex_defuse::OpId>>,
}

impl Operation for Mark {
    fn name(&self) -> &'static str {
        "mark"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        let v = cx.values();
        cx.define(v.field("m"), cx.args()[0]);
        let def = self.def.lock().unwrap().expect("the def op");
        cx.child(def, vec![v.field("c").0, cx.args()[0]]);
        Ok(cx.args()[0])
    }
}

/// `[]`: reads `m` and outputs it. Counts its runs.
struct Reader {
    runs: AtomicU64,
}

impl Operation for Reader {
    fn name(&self) -> &'static str {
        "reader"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        let v = cx.values();
        let x = cx.read(v.field("m"))?;
        Ok(x.unwrap_or(ValueId::UNIT))
    }

    fn contributes(&self, _: &[ValueId], _: &Values, _: Field) -> bool {
        false
    }
}

/// The engine, the placer, mark and reader operations, and the ids of
/// def, mark, placer and reader.
type Setup = (
    Engine,
    Arc<Placer>,
    Arc<Mark>,
    Arc<Reader>,
    phitex_defuse::OpId,
    phitex_defuse::OpId,
    phitex_defuse::OpId,
    phitex_defuse::OpId,
);

fn setup() -> Setup {
    let e = Engine::new();
    let def = e.register(Arc::new(Def));
    let mk = Arc::new(Mark {
        runs: AtomicU64::new(0),
        def: std::sync::Mutex::new(Some(def)),
    });
    let mark = e.register(mk.clone());
    let pl = Arc::new(Placer {
        runs: AtomicU64::new(0),
        mark: std::sync::Mutex::new(Some(mark)),
    });
    let placer = e.register(pl.clone());
    let rd = Arc::new(Reader {
        runs: AtomicU64::new(0),
    });
    let reader = e.register(rd.clone());
    (e, pl, mk, rd, def, mark, placer, reader)
}

/// Line: A (def), B (def), the placer placing X=Mark after A, a reader R
/// after B. Then the placer's text is edited to place X after B: X is the
/// same node, it ran once more, its definition stands after B, R was
/// re-asked once, and X's child is the same node, after X.
#[test]
fn a_moved_placement_keeps_its_node_and_its_placements() {
    let (e, pl, mk, rd, def, _mark, placer, reader) = setup();
    let v = e.values();
    let u = e.new_unit();
    let a = e.push(u, def, vec![v.field("a").0, v.int(1)]);
    let b = e.push(u, def, vec![v.field("b").0, v.int(2)]);
    let p = e.push(u, placer, vec![v.int(i64::try_from(a.raw()).unwrap()), v.int(7)]);
    let r = e.push(u, reader, vec![]);
    let rep = e.evaluate(2).unwrap();
    assert_eq!(e.output(r).and_then(|x| v.as_int(x)), Some(7), "{rep:?}");
    let x1 = e.placed_by(p);
    assert_eq!(x1.len(), 1, "one placement: {rep:?}");
    let child1 = e.placed_by(x1[0]);
    assert_eq!(child1.len(), 1);
    let (mk_runs, rd_runs) = (mk.runs.load(Ordering::SeqCst), rd.runs.load(Ordering::SeqCst));
    // the placer now places X after B
    e.replace(p, placer, vec![v.int(i64::try_from(b.raw()).unwrap()), v.int(7)]);
    let rep = e.evaluate(2).unwrap();
    let x2 = e.placed_by(p);
    assert_eq!(x2, x1, "the same node, relocated: {rep:?}");
    assert_eq!(e.placed_by(x2[0]), child1, "its own placement follows it: {rep:?}");
    assert_eq!(
        mk.runs.load(Ordering::SeqCst),
        mk_runs + 1,
        "X ran once more at its new place: {rep:?}"
    );
    assert!(e.before(b, x2[0]), "X stands after B now");
    assert_eq!(rep.placements_moved, 1, "{rep:?}");
    assert_eq!(e.output(r).and_then(|x| v.as_int(x)), Some(7), "{rep:?}");
    assert!(
        rd.runs.load(Ordering::SeqCst) <= rd_runs + 1,
        "the reader re-asked at most once: {rep:?}"
    );
    assert_eq!(pl.runs.load(Ordering::SeqCst), 2);
    assert!(e.check_invariants().is_empty(), "{:?}", e.check_invariants());
}

/// A reader between the old and the new place: it read X's `m` before the
/// move and answers none after it (nothing defines `m` before it now).
#[test]
fn a_relocation_re_asks_the_readers_at_the_old_place() {
    let (e, _pl, _mk, rd, def, _mark, placer, reader) = setup();
    let v = e.values();
    let u = e.new_unit();
    let a = e.push(u, def, vec![v.field("a").0, v.int(1)]);
    let p = e.push(u, placer, vec![v.int(i64::try_from(a.raw()).unwrap()), v.int(7)]);
    let r1 = e.push(u, reader, vec![]);
    let b = e.push(u, def, vec![v.field("b").0, v.int(2)]);
    let r2 = e.push(u, reader, vec![]);
    let rep = e.evaluate(2).unwrap();
    assert_eq!(e.output(r1).and_then(|x| v.as_int(x)), Some(7), "{rep:?}");
    assert_eq!(e.output(r2).and_then(|x| v.as_int(x)), Some(7), "{rep:?}");
    let before = rd.runs.load(Ordering::SeqCst);
    e.replace(p, placer, vec![v.int(i64::try_from(b.raw()).unwrap()), v.int(7)]);
    let rep = e.evaluate(2).unwrap();
    assert_eq!(e.output(r1), Some(ValueId::UNIT), "r1 stands before X now: {rep:?}");
    assert_eq!(e.output(r2).and_then(|x| v.as_int(x)), Some(7), "{rep:?}");
    assert_eq!(rd.runs.load(Ordering::SeqCst), before + 1, "only r1 re-asked: {rep:?}");
    assert_eq!(rep.placements_moved, 1, "{rep:?}");
    assert!(e.check_invariants().is_empty(), "{:?}", e.check_invariants());
}

/// `[key]`: defines `m` := key globally. Counts its runs.
struct GMark {
    runs: AtomicU64,
}

impl Operation for GMark {
    fn name(&self) -> &'static str {
        "gmark"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        let v = cx.values();
        cx.define_with(v.field("m"), cx.args()[0], phitex_defuse::Locality::Global);
        Ok(cx.args()[0])
    }
}

/// `[open?]`: opens one scope after itself (args `[1]`), or closes one
/// before itself (`[0]`).
struct Bracket;

impl Operation for Bracket {
    fn name(&self) -> &'static str {
        "bracket"
    }

    fn effect(&self, args: &[ValueId], v: &Values) -> phitex_defuse::Effect {
        if v.as_int(args[0]) == Some(1) {
            phitex_defuse::Effect::Open
        } else {
            phitex_defuse::Effect::Close
        }
    }

    fn run(&self, _cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        Ok(ValueId::UNIT)
    }
}

/// A node that defines `m` globally inside a scope, moved within it: a
/// reader past the scope's close sees its definition at the new place as
/// at the old, and is not run again. Its definitions were filed at the
/// new place at depth 0, seen only inside the scope, so the reader was
/// re-asked into the definition before the scope (none here), ran, and
/// ran again once the moved node had (Grail: the routine that voids a
/// float's box moved, every later routine reading the class's box ran
/// again, mc 79156).
#[test]
fn a_global_definition_moved_inside_a_scope_still_reaches_past_its_close() {
    let e = Engine::new();
    let v = e.values();
    let def = e.register(Arc::new(Def));
    let gm = Arc::new(GMark {
        runs: AtomicU64::new(0),
    });
    let gmark = e.register(gm.clone());
    let pl = Arc::new(Placer {
        runs: AtomicU64::new(0),
        mark: std::sync::Mutex::new(Some(gmark)),
    });
    let placer = e.register(pl.clone());
    let rd = Arc::new(Reader {
        runs: AtomicU64::new(0),
    });
    let reader = e.register(rd.clone());
    let bracket = e.register(Arc::new(Bracket));
    let u = e.new_unit();
    let _open = e.push(u, bracket, vec![v.int(1)]);
    let a = e.push(u, def, vec![v.field("a").0, v.int(1)]);
    let b = e.push(u, def, vec![v.field("b").0, v.int(2)]);
    let p = e.push(u, placer, vec![v.int(i64::try_from(a.raw()).unwrap()), v.int(7)]);
    let _close = e.push(u, bracket, vec![v.int(0)]);
    let r = e.push(u, reader, vec![]);
    let rep = e.evaluate(2).unwrap();
    assert_eq!(e.output(r).and_then(|x| v.as_int(x)), Some(7), "{rep:?}");
    let x1 = e.placed_by(p);
    let (gm_runs, rd_runs) = (gm.runs.load(Ordering::SeqCst), rd.runs.load(Ordering::SeqCst));
    // the placer now places X after B, still inside the scope
    e.replace(p, placer, vec![v.int(i64::try_from(b.raw()).unwrap()), v.int(7)]);
    let rep = e.evaluate(2).unwrap();
    assert_eq!(e.placed_by(p), x1, "the same node, relocated: {rep:?}");
    assert!(e.before(b, x1[0]), "X stands after B now");
    assert_eq!(rep.placements_moved, 1, "{rep:?}");
    assert_eq!(gm.runs.load(Ordering::SeqCst), gm_runs + 1, "X ran once more: {rep:?}");
    assert_eq!(e.output(r).and_then(|x| v.as_int(x)), Some(7), "{rep:?}");
    assert_eq!(
        rd.runs.load(Ordering::SeqCst),
        rd_runs,
        "the reader past the scope's close is not run again: {rep:?}"
    );
    assert!(e.check_invariants().is_empty(), "{:?}", e.check_invariants());
}

/// `[key]`: reads `a` and defines `m` := it. Counts its runs.
struct CopyA {
    runs: AtomicU64,
}

impl Operation for CopyA {
    fn name(&self) -> &'static str {
        "copy"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        let v = cx.values();
        let a = cx.read(v.field("a"))?.unwrap_or(ValueId::UNIT);
        cx.define(v.field("m"), a);
        Ok(a)
    }
}

/// `[]`: reads `a`, then `m`, and outputs `m`. Counts its runs.
struct Reader2 {
    runs: AtomicU64,
}

impl Operation for Reader2 {
    fn name(&self) -> &'static str {
        "reader2"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        let v = cx.values();
        cx.read(v.field("a"))?;
        Ok(cx.read(v.field("m"))?.unwrap_or(ValueId::UNIT))
    }
}

/// A node queued to run (its read moved) and then moved before readers
/// of its definition runs before them, at its new place: queued at its
/// old place's key, it ran after them, and each ran twice (Grail's cold
/// build, a page's routine moved to the piece it now fires in after the
/// text before it changed: the pieces after that piece held at the
/// frontier on the routine's definitions until it ran, 331 holds in a
/// pass, mc 79156).
#[test]
fn a_queued_node_moved_before_its_readers_runs_before_them() {
    let e = Engine::new();
    let v = e.values();
    let def = e.register(Arc::new(Def));
    let cp = Arc::new(CopyA {
        runs: AtomicU64::new(0),
    });
    let copy = e.register(cp.clone());
    let pl = Arc::new(Placer {
        runs: AtomicU64::new(0),
        mark: std::sync::Mutex::new(Some(copy)),
    });
    let placer = e.register(pl.clone());
    let rd = Arc::new(Reader2 {
        runs: AtomicU64::new(0),
    });
    let reader = e.register(rd.clone());
    let u = e.new_unit();
    let a = e.push(u, def, vec![v.field("a").0, v.int(1)]);
    let p0 = e.push(u, def, vec![v.field("b").0, v.int(0)]);
    // the placer stands before the readers, placing X after `z`, after
    // them: they see none
    let p = e.push(u, placer, vec![v.int(0), v.int(7)]);
    let rs: Vec<NodeId> = (0..4).map(|_| e.push(u, reader, vec![])).collect();
    let z = e.push(u, def, vec![v.field("z").0, v.int(0)]);
    e.replace(p, placer, vec![v.int(i64::try_from(z.raw()).unwrap()), v.int(7)]);
    let rep = e.evaluate(1).unwrap();
    assert_eq!(e.output(rs[0]), Some(ValueId::UNIT), "{rep:?}");
    let x1 = e.placed_by(p);
    assert_eq!(x1.len(), 1);
    let rd_runs = rd.runs.load(Ordering::SeqCst);
    // `a` changes (X and the readers are queued to run again) and X moves
    // after `p0`, before the readers
    e.replace(a, def, vec![v.field("a").0, v.int(2)]);
    e.replace(p, placer, vec![v.int(i64::try_from(p0.raw()).unwrap()), v.int(7)]);
    let rep = e.evaluate(1).unwrap();
    assert_eq!(e.placed_by(p), x1, "the same node, relocated: {rep:?}");
    assert!(e.before(x1[0], rs[0]), "X stands before the readers now");
    for &r in &rs {
        assert_eq!(e.output(r).and_then(|x| v.as_int(x)), Some(2), "{rep:?}");
    }
    assert_eq!(
        rd.runs.load(Ordering::SeqCst),
        rd_runs + rs.len() as u64,
        "each reader ran once, after X: {rep:?}"
    );
    assert!(e.check_invariants().is_empty(), "{:?}", e.check_invariants());
}

/// `[key]`: places two children, `Def [c, key]` and `Def [d, key]`.
struct TwoKids {
    def: phitex_defuse::OpId,
}

impl Operation for TwoKids {
    fn name(&self) -> &'static str {
        "twokids"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let v = cx.values();
        cx.child(self.def, vec![v.field("c").0, cx.args()[0]]);
        cx.child(self.def, vec![v.field("d").0, cx.args()[0]]);
        Ok(ValueId::UNIT)
    }
}

/// `[after_raw, key]`: places `TwoKids [key]` after the node `after_raw`.
struct PlacerTwo {
    kids: phitex_defuse::OpId,
}

impl Operation for PlacerTwo {
    fn name(&self) -> &'static str {
        "placertwo"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let v = cx.values();
        let after = NodeId::from_raw(v.as_int(cx.args()[0]).unwrap_or(0).unsigned_abs());
        cx.follow_after(after, self.kids, vec![cx.args()[1]]);
        Ok(ValueId::UNIT)
    }
}

/// X, with two children, moved back from after B to after A: its children
/// go with it when it runs there, each right after the one before it. The
/// first's new place was looked for after the second, its sibling still at
/// the old place (a page's writers left there, and the finisher placed
/// after that page's finisher with them, numerica at -j8: a page out of
/// order).
#[test]
fn placements_moved_back_together_stand_with_their_placer() {
    let e = Engine::new();
    let def = e.register(Arc::new(Def));
    let kids = e.register(Arc::new(TwoKids { def }));
    let placer = e.register(Arc::new(PlacerTwo { kids }));
    let v = e.values();
    let u = e.new_unit();
    let a = e.push(u, def, vec![v.field("a").0, v.int(1)]);
    let b = e.push(u, def, vec![v.field("b").0, v.int(2)]);
    let p = e.push(u, placer, vec![v.int(i64::try_from(b.raw()).unwrap()), v.int(7)]);
    e.evaluate(1).unwrap();
    let x = e.placed_by(p);
    let c = e.placed_by(x[0]);
    assert_eq!(c.len(), 2);
    assert!(e.before(b, x[0]) && e.before(b, c[0]));
    e.replace(p, placer, vec![v.int(i64::try_from(a.raw()).unwrap()), v.int(7)]);
    e.evaluate(1).unwrap();
    assert_eq!(e.placed_by(p), x, "the same node");
    assert_eq!(e.placed_by(x[0]), c, "the same children");
    assert!(e.before(a, x[0]) && e.before(x[0], c[0]) && e.before(c[0], c[1]));
    assert!(e.before(c[1], b), "its children before B: {:?}", e.order(u));
    assert!(e.check_invariants().is_empty(), "{:?}", e.check_invariants());
}

/// Line: A, B, the placer P placing X = Mark after B (X places its child
/// C), then a second placer Q placing Y = Mark after X. P is edited to
/// place X after A, before B: X moves back, and C and Y, which stand
/// under X, go with it, in their order, before B. Left after B, C stood
/// past B, and Y, placed after X and its children, after C there
/// (numerica at -j4: a page's finisher after its piece's next pages).
#[test]
fn a_placement_moved_back_takes_what_stands_under_it() {
    let (e, _pl, _mk, _rd, def, _mark, placer, _reader) = setup();
    let v = e.values();
    let u = e.new_unit();
    let raw = |n: NodeId| v.int(i64::try_from(n.raw()).unwrap());
    let a = e.push(u, def, vec![v.field("a").0, v.int(1)]);
    let b = e.push(u, def, vec![v.field("b").0, v.int(2)]);
    let p = e.push(u, placer, vec![raw(b), v.int(7)]);
    let rep = e.evaluate(2).unwrap();
    let x = e.placed_by(p);
    assert_eq!(x.len(), 1, "{rep:?}");
    let x = x[0];
    let c = e.placed_by(x);
    assert_eq!(c.len(), 1, "{rep:?}");
    let c = c[0];
    let q = e.push(u, placer, vec![raw(x), v.int(8)]);
    let rep = e.evaluate(2).unwrap();
    let y = e.placed_by(q);
    assert_eq!(y.len(), 1, "{rep:?}");
    let y = y[0];
    assert!(
        e.before(b, x) && e.before(x, c) && e.before(c, y),
        "X, C, Y after B: {rep:?}"
    );
    e.replace(p, placer, vec![raw(a), v.int(7)]);
    let rep = e.evaluate(2).unwrap();
    assert_eq!(e.placed_by(p), vec![x], "the same node, relocated: {rep:?}");
    assert!(e.before(a, x) && e.before(x, b), "X between A and B: {rep:?}");
    assert!(
        e.before(x, c) && e.before(c, b),
        "its child C with it, before B: {rep:?}"
    );
    assert!(
        e.before(c, y) && e.before(y, b),
        "Y, placed after X, with it, before B: {rep:?}"
    );
    assert!(e.check_invariants().is_empty(), "{:?}", e.check_invariants());
}

/// `[key]`: places `OpenClaim [key]` and `Bracket [0]` (a close) as its
/// children, in that order.
struct Group {
    ops: std::sync::OnceLock<(phitex_defuse::OpId, phitex_defuse::OpId)>,
}

impl Operation for Group {
    fn name(&self) -> &'static str {
        "group"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let (open, bracket) = *self.ops.get().expect("registered");
        let v = cx.values();
        cx.child(open, vec![cx.args()[0]]);
        cx.child(bracket, vec![v.int(0)]);
        Ok(ValueId::UNIT)
    }
}

/// `[key]`: opens one scope after itself, defines `m` := key inside it
/// and claims its next sibling: a piece that reads on into the piece
/// after it, whose text closes a scope it never closes here.
struct OpenClaim;

impl Operation for OpenClaim {
    fn name(&self) -> &'static str {
        "open_claim"
    }

    fn effect(&self, _: &[ValueId], _: &Values) -> phitex_defuse::Effect {
        phitex_defuse::Effect::Open
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let v = cx.values();
        cx.define_with(v.field("m"), cx.args()[0], phitex_defuse::Locality::Scope);
        let _ = cx.following(0);
        cx.claim(1);
        Ok(cx.args()[0])
    }
}

/// A sibling taken by a claim has no brackets, and keeps none when its
/// placer moves: `land` filed a moved node's brackets from its record or
/// its operation's static effect whether or not a claim held it, so a
/// close taken (its scope left open by the piece that read it) closed the
/// scope again at its new place, and nothing took it back out (a taken
/// node does not run). gerdoc at -j4, about 1 build in 7 on acclnode11:
/// a paragraph's pieces moved; `\end{tabular}`, read by the
/// `\begin{tabular}` piece's continuation, closed the quote it stood in,
/// and the `\end{quote}` after read the document's `\@currenvir`
/// ("\begin{document} ended by \end{quote}").
#[test]
fn a_taken_sibling_moved_with_its_placer_files_no_brackets() {
    let e = Engine::new();
    let v = e.values();
    let def = e.register(Arc::new(Def));
    let open = e.register(Arc::new(OpenClaim));
    let bracket = e.register(Arc::new(Bracket));
    let gr = Arc::new(Group {
        ops: std::sync::OnceLock::new(),
    });
    let group = e.register(gr.clone());
    gr.ops.set((open, bracket)).ok();
    let pl = Arc::new(Placer {
        runs: AtomicU64::new(0),
        mark: std::sync::Mutex::new(Some(group)),
    });
    let placer = e.register(pl);
    let rd = Arc::new(Reader {
        runs: AtomicU64::new(0),
    });
    let reader = e.register(rd);
    let u = e.new_unit();
    let raw = |n: NodeId| v.int(i64::try_from(n.raw()).unwrap());
    let a = e.push(u, def, vec![v.field("a").0, v.int(1)]);
    let b = e.push(u, def, vec![v.field("b").0, v.int(2)]);
    let p = e.push(u, placer, vec![raw(b), v.int(7)]);
    let r = e.push(u, reader, vec![]);
    let rep = e.evaluate(1).unwrap();
    let g = e.placed_by(p);
    assert_eq!(g.len(), 1, "{rep:?}");
    let kids = e.placed_by(g[0]);
    assert_eq!(kids.len(), 2, "{rep:?}");
    assert_eq!(
        e.output(r).and_then(|x| v.as_int(x)),
        Some(7),
        "the close is taken, the scope stays open: {rep:?}"
    );
    // the placer now places the group after A, back past B: it moves
    // with its pieces, and the claim stays (its sibling stands after it)
    e.replace(p, placer, vec![raw(a), v.int(7)]);
    let rep = e.evaluate(1).unwrap();
    assert_eq!(e.placed_by(p), g, "the same node, relocated: {rep:?}");
    assert_eq!(e.placed_by(g[0]), kids, "its pieces with it: {rep:?}");
    assert!(e.before(kids[1], b), "the close stands before B now: {rep:?}");
    assert_eq!(
        e.output(r).and_then(|x| v.as_int(x)),
        Some(7),
        "the close moved, still taken, closes nothing: {rep:?}"
    );
    assert!(e.check_invariants().is_empty(), "{:?}", e.check_invariants());
}

/// `[after_raw, key]`: `Placer`'s placement, its run held at a gate once
/// the gate is set, until the gate opens.
struct GatedPlacer {
    mark: phitex_defuse::OpId,
    gate: std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>>,
}

impl Operation for GatedPlacer {
    fn name(&self) -> &'static str {
        "gatedplacer"
    }

    // (as the page loop's: not held for the nodes before it)
    fn works_at_frontier(&self) -> bool {
        true
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        if let Some(g) = self.gate.lock().unwrap().take() {
            g.recv_timeout(std::time::Duration::from_secs(20))
                .expect("the gate opens");
        }
        let v = cx.values();
        let after = NodeId::from_raw(v.as_int(cx.args()[0]).unwrap_or(0).unsigned_abs());
        cx.follow_after(after, self.mark, vec![cx.args()[1]]);
        Ok(ValueId::UNIT)
    }
}

/// Line: A, B, C, the placer P placing X = Mark after A, a second placer
/// Q placing Y = Mark after X: Y stands under X. Then, in one edit, P
/// places X after B and Q places Y after C. P's commit moves X with what
/// stands under it, Y among them; Q's commit moves Y after C while P's
/// move is under way, after it listed Y and before it lifts Y (held there
/// by the engine's move hook). Y stands after C, where Q placed it: taken
/// along with X, it stood after X with its anchor C, and nothing asked Q
/// again (deck2 at -j8: a page's finisher past the frame pieces after its
/// page's, its slides out of order).
#[test]
fn a_node_its_placer_moved_while_another_move_listed_it_stays_where_its_placer_put_it() {
    let e = Engine::new();
    let def = e.register(Arc::new(Def));
    let mark = e.register(Arc::new(Mark {
        runs: AtomicU64::new(0),
        def: std::sync::Mutex::new(Some(def)),
    }));
    let placer = e.register(Arc::new(Placer {
        runs: AtomicU64::new(0),
        mark: std::sync::Mutex::new(Some(mark)),
    }));
    let gq = Arc::new(GatedPlacer {
        mark,
        gate: std::sync::Mutex::new(None),
    });
    let gated = e.register(gq.clone());
    let v = e.values();
    let u = e.new_unit();
    let raw = |n: NodeId| v.int(i64::try_from(n.raw()).unwrap());
    let a = e.push(u, def, vec![v.field("a").0, v.int(1)]);
    let b = e.push(u, def, vec![v.field("b").0, v.int(2)]);
    let c = e.push(u, def, vec![v.field("c").0, v.int(3)]);
    let p = e.push(u, placer, vec![raw(a), v.int(7)]);
    // (edited with P and Q: a worker taking the node after the first of
    // another's queue takes Q or P while the other runs, `sched::Ready`)
    let z = e.push(u, def, vec![v.field("z").0, v.int(1)]);
    let q = e.push(u, gated, vec![raw(a), v.int(8)]);
    e.evaluate(2).unwrap();
    let x = e.placed_by(p)[0];
    e.replace(q, gated, vec![raw(x), v.int(8)]);
    let rep = e.evaluate(2).unwrap();
    let y = e.placed_by(q)[0];
    assert!(
        e.before(a, x) && e.before(x, y) && e.before(y, b),
        "Y under X, after A: {:?} {rep:?}",
        e.order(u)
    );
    // Q's run waits until P's move has listed Y and is about to lift it;
    // P's move waits there until Q's commit has moved Y
    let (open_gate, gate) = std::sync::mpsc::channel();
    *gq.gate.lock().unwrap() = Some(gate);
    let (moved_tx, moved_rx) = std::sync::mpsc::channel::<()>();
    let moved_rx = std::sync::Mutex::new(moved_rx);
    let open_gate = std::sync::Mutex::new(open_gate);
    let moved_tx = std::sync::Mutex::new(moved_tx);
    let held = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let held2 = held.clone();
    e.set_move_hook(Box::new(move |at, by, n| {
        if at == "lift" && by == p && n == y && !held2.swap(true, Ordering::SeqCst) {
            open_gate.lock().unwrap().send(()).unwrap();
            moved_rx
                .lock()
                .unwrap()
                .recv_timeout(std::time::Duration::from_secs(20))
                .expect("Q's commit moved Y");
        }
        if at == "done" && by == q && n == y {
            let _ = moved_tx.lock().unwrap().send(());
        }
    }));
    e.replace(p, placer, vec![raw(b), v.int(7)]);
    e.replace(z, def, vec![v.field("z").0, v.int(2)]);
    e.replace(q, gated, vec![raw(c), v.int(8)]);
    let rep = e.evaluate(4).unwrap();
    assert!(held.load(Ordering::SeqCst), "P's move listed Y: {rep:?}");
    assert_eq!(e.placed_by(p), vec![x], "{rep:?}");
    assert_eq!(e.placed_by(q), vec![y], "{rep:?}");
    assert!(e.before(b, x) && e.before(x, c), "X after B: {:?}", e.order(u));
    assert!(e.before(c, y), "Y after C, where Q placed it: {:?} {rep:?}", e.order(u));
    assert!(e.check_invariants().is_empty(), "{:?}", e.check_invariants());
}

/// Line: A, B, C, P placing X = Mark after A, Q placing Y = Mark after B. Then
/// P places X after C and Q places Y after X, Q's commit coming while X is
/// lifted and not landed yet (held there by the engine's move hook), standing
/// nowhere: Y stands after X where it landed. Every label is past none, and Y
/// was taken to stand after X already where it was, before C; no read says where
/// Q put it, so nothing asked Q again (acm at -j16 on starts, 1 build in 6000,
/// the piece its page's loop named made and not placed yet: the page's finisher
/// stayed before the float it was to take, "Float(s) lost").
#[test]
fn a_node_placed_after_one_lifted_goes_after_it_where_it_lands() {
    let e = Engine::new();
    let def = e.register(Arc::new(Def));
    let mark = e.register(Arc::new(Mark {
        runs: AtomicU64::new(0),
        def: std::sync::Mutex::new(Some(def)),
    }));
    let placer = e.register(Arc::new(Placer {
        runs: AtomicU64::new(0),
        mark: std::sync::Mutex::new(Some(mark)),
    }));
    let gq = Arc::new(GatedPlacer {
        mark,
        gate: std::sync::Mutex::new(None),
    });
    let gated = e.register(gq.clone());
    let (v, u) = (e.values(), e.new_unit());
    let raw = |n: NodeId| v.int(i64::try_from(n.raw()).unwrap());
    let [a, b, c] = ["a", "b", "c"].map(|f| e.push(u, def, vec![v.field(f).0, v.int(1)]));
    let p = e.push(u, placer, vec![raw(a), v.int(7)]);
    let z = e.push(u, def, vec![v.field("z").0, v.int(1)]);
    let q = e.push(u, gated, vec![raw(b), v.int(8)]);
    e.evaluate(2).unwrap();
    let (x, y) = (e.placed_by(p)[0], e.placed_by(q)[0]);
    assert!(e.before(x, b) && e.before(b, y) && e.before(y, c), "{:?}", e.order(u));
    let (open_gate, gate) = std::sync::mpsc::channel();
    *gq.gate.lock().unwrap() = Some(gate);
    let open_gate = std::sync::Mutex::new(open_gate);
    let held = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let held2 = held.clone();
    e.set_move_hook(Box::new(move |at, by, n| {
        if at == "land" && by == p && n == x && !held2.swap(true, Ordering::SeqCst) {
            open_gate.lock().unwrap().send(()).unwrap();
            // (Q's commit cannot end before X lands: time enough to come to it)
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
    }));
    e.replace(p, placer, vec![raw(c), v.int(7)]);
    e.replace(z, def, vec![v.field("z").0, v.int(2)]);
    e.replace(q, gated, vec![raw(x), v.int(8)]);
    let rep = e.evaluate(4).unwrap();
    assert!(held.load(Ordering::SeqCst), "X was moved: {rep:?}");
    assert_eq!((e.placed_by(p), e.placed_by(q)), (vec![x], vec![y]), "{rep:?}");
    assert!(e.before(c, x) && e.before(x, y), "C, X, Y: {:?}", e.order(u));
    assert!(e.check_invariants().is_empty(), "{:?}", e.check_invariants());
}

/// `[f, a, b, c, key]`: places `Mark [key]` after node a, b or c, as f is 0, 1
/// or 2.
struct Chooser(phitex_defuse::OpId);

impl Operation for Chooser {
    fn name(&self) -> &'static str {
        "chooser"
    }

    // (as the page loop's: not held for the nodes before it)
    fn works_at_frontier(&self) -> bool {
        true
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let args = cx.args().to_vec();
        let v = cx.values();
        let k = cx.read(Field(args[0]))?.and_then(|x| v.as_int(x)).unwrap_or(0);
        let at = args[1 + usize::try_from(k).unwrap()];
        let at = NodeId::from_raw(v.as_int(at).unwrap_or(0).unsigned_abs());
        cx.follow_after(at, self.0, vec![args[4]]);
        Ok(ValueId::UNIT)
    }
}

/// `[f, x]`: defines f := x once the gate opens.
struct GatedDef(std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>>);

impl Operation for GatedDef {
    fn name(&self) -> &'static str {
        "gateddef"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        if let Some(g) = self.0.lock().unwrap().take() {
            g.recv_timeout(std::time::Duration::from_secs(20))
                .expect("the gate opens");
        }
        cx.define(Field(cx.args()[0]), cx.args()[1]);
        Ok(ValueId::UNIT)
    }
}

/// Line: D, A, B, C, P placing X = Mark after A, G, H, Q placing Y = Mark after B
/// while f is 2, after X while it is 0, after A while it is 1. In an edit P moves
/// X after C. While X is lifted G makes f 0: Q puts Y after X, and P's move is to
/// see to it that Y stands after X once it is done. As it is about to, H makes f
/// 1, and Q puts Y after A: P's move leaves Y there. It took Y after X again, with
/// A for its anchor, and nothing asked Q any more.
#[test]
fn a_node_its_placer_moved_since_is_not_put_after_the_one_on_the_move() {
    let e = Engine::new();
    let def = e.register(Arc::new(Def));
    let mark = e.register(Arc::new(Mark {
        runs: AtomicU64::new(0),
        def: std::sync::Mutex::new(Some(def)),
    }));
    let placer = e.register(Arc::new(Placer {
        runs: AtomicU64::new(0),
        mark: std::sync::Mutex::new(Some(mark)),
    }));
    let chooser = e.register(Arc::new(Chooser(mark)));
    let gate = || {
        let (open, gate) = std::sync::mpsc::channel();
        (std::sync::Mutex::new(open), GatedDef(std::sync::Mutex::new(Some(gate))))
    };
    let ((open_g, g_op), (open_h, h_op)) = (gate(), gate());
    let (g_op, h_op) = (e.register(Arc::new(g_op)), e.register(Arc::new(h_op)));
    let (v, u) = (e.values(), e.new_unit());
    let raw = |n: NodeId| v.int(i64::try_from(n.raw()).unwrap());
    let f = v.field("f").0;
    e.push(u, def, vec![f, v.int(2)]);
    let push = |x: &str| e.push(u, def, vec![v.field(x).0, v.int(1)]);
    let [a, b, c] = ["a", "b", "c"].map(push);
    let p = e.push(u, placer, vec![raw(a), v.int(7)]);
    // (edited too: what waits behind a node held here is for other workers)
    let [z0, g, z1, h, z2] = ["z0", "g", "z1", "h", "z2"].map(push);
    let q = e.push(u, chooser, vec![f, raw(a), raw(a), raw(b), v.int(8)]);
    let z3 = push("z3");
    e.evaluate(2).unwrap();
    let (x, y) = (e.placed_by(p)[0], e.placed_by(q)[0]);
    assert!(e.before(x, b) && e.before(b, y) && e.before(y, c), "{:?}", e.order(u));
    let (seen_tx, seen_rx) = std::sync::mpsc::channel::<()>();
    let (seen_tx, seen_rx) = (std::sync::Mutex::new(seen_tx), std::sync::Mutex::new(seen_rx));
    let step = Arc::new(AtomicU64::new(0));
    let step2 = step.clone();
    let pause = || std::thread::sleep(std::time::Duration::from_millis(300));
    e.set_move_hook(Box::new(move |at, by, n| {
        // (Q's commit looks whether Y stands where it is placed)
        let q_commits = || {
            let rx = seen_rx.lock().unwrap();
            rx.recv_timeout(std::time::Duration::from_secs(20))
                .expect("Q's next commit");
        };
        let next = |k: u64| {
            step2
                .compare_exchange(k, k + 1, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
        };
        if at == "keep" && by == q {
            seen_tx.lock().unwrap().send(()).unwrap();
        } else if at == "land" && by == p && n == x && next(0) {
            q_commits();
            open_g.lock().unwrap().send(()).unwrap();
            q_commits();
        } else if at == "done" && by == p && n == x && next(1) {
            // (Q's commit ends, and leaves Y to P's move)
            pause();
        } else if at == "late" && n == y && next(2) {
            open_h.lock().unwrap().send(()).unwrap();
            q_commits();
            // (and ends)
            pause();
        }
    }));
    e.replace(g, g_op, vec![f, v.int(0)]);
    e.replace(h, h_op, vec![f, v.int(1)]);
    for (z, name) in [(z0, "z0"), (z1, "z1"), (z2, "z2"), (z3, "z3")] {
        e.replace(z, def, vec![v.field(name).0, v.int(2)]);
    }
    e.replace(p, placer, vec![raw(c), v.int(7)]);
    e.replace(q, chooser, vec![f, raw(x), raw(a), raw(b), v.int(8)]);
    let rep = e.evaluate(8).unwrap();
    assert_eq!(step.load(Ordering::SeqCst), 3, "Y was left to P's move: {rep:?}");
    assert_eq!((e.placed_by(p), e.placed_by(q)), (vec![x], vec![y]), "{rep:?}");
    assert!(e.before(c, x), "X after C: {:?}", e.order(u));
    assert!(e.before(a, y) && e.before(y, b), "Y after A: {:?} {rep:?}", e.order(u));
    assert!(e.check_invariants().is_empty(), "{:?}", e.check_invariants());
}

/// `[key]`: contributes key to `k`.
struct Adds;

impl Operation for Adds {
    fn name(&self) -> &'static str {
        "adds"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let x = cx.values().seq_unit(cx.args()[0]);
        cx.contribute(cx.values().field("k"), x);
        Ok(ValueId::UNIT)
    }
}

/// `[from]`: outputs how many contributions to `k` stand after node `from`
/// before itself.
struct Counts;

impl Operation for Counts {
    fn name(&self) -> &'static str {
        "counts"
    }

    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let v = cx.values();
        let from = NodeId::from_raw(v.as_int(cx.args()[0]).unwrap_or(0).unsigned_abs());
        let x = cx.fold(v.field("k"), Some(from), None)?;
        let n = cx.values().seq_to_vec(x).len();
        Ok(cx.values().int(i64::try_from(n).unwrap_or(-1)))
    }
}

/// A contributor moved away from just after the node a range begins at: the
/// range's reader is asked again, also where the move relabelled the segment
/// (the room after the new place used up), so that the old place is known by
/// the node before it alone, the one the range begins after.
#[test]
fn a_contributor_moved_from_just_after_a_ranges_start_asks_its_reader() {
    for fill in 0..80 {
        let e = Engine::new();
        let def = e.register(Arc::new(Def));
        let adds = e.register(Arc::new(Adds));
        let counts = e.register(Arc::new(Counts));
        let placer = e.register(Arc::new(Placer {
            runs: AtomicU64::new(0),
            mark: std::sync::Mutex::new(Some(adds)),
        }));
        let v = e.values();
        let raw = |n: NodeId| v.int(i64::try_from(n.raw()).unwrap());
        let u = e.new_unit();
        let p = e.push(u, placer, vec![v.int(0), v.int(7)]);
        let a = e.push(u, def, vec![v.field("a").0, v.int(1)]);
        let r = e.push(u, counts, vec![raw(a)]);
        let b = e.push(u, def, vec![v.field("b").0, v.int(2)]);
        e.replace(p, placer, vec![raw(a), v.int(7)]);
        e.evaluate(2).unwrap();
        assert_eq!(e.output(r), Some(v.int(1)), "fill {fill}");
        for i in 0..fill {
            e.insert_after(b, def, vec![v.field(&format!("f{i}")).0, v.int(i)]);
        }
        e.evaluate(2).unwrap();
        e.replace(p, placer, vec![raw(b), v.int(7)]);
        e.evaluate(2).unwrap();
        assert_eq!(e.output(r), Some(v.int(0)), "fill {fill}");
        assert_eq!(e.unheld(), Vec::<String>::new(), "fill {fill}");
        assert!(e.check_invariants().is_empty(), "fill {fill}");
    }
}
