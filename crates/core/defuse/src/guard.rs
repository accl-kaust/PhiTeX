//! The readers of a field at a node, found from the records
//! (docs/spec-guard-reads.md §2.2-§3): no reader is filed anywhere.
//!
//! A node's record holds its reads (`reads::Reads`, by field); a read at
//! another node's position is found through that node's
//! [`Foreign::readers`], a derived read's witness in its
//! [`Foreign::witness`]. A segment keeps the fields read at its nodes
//! (`segment::Inner::guarded`), and the field index the segments whose
//! set has a field (`Engine::readers`), so a walk scans only the nodes
//! of segments that read its field, up to the definition that hides the
//! one walked from.

use crate::api::NodeId;
use crate::engine::Engine;
use crate::node::{Anchor, ReadKind, ReadRec};
use crate::segment::{Guarded, Inner, Reader};
use crate::values::{Field, FxHashSet};

/// What other nodes read at a node: the readers whose records hold reads
/// anchored at it (`At::Before`, `At::AfterOwn`), and the witnesses of
/// derived reads filed at it (`commit::file_witness`). Filed under the
/// node's segment's lock by the reader's commit.
#[derive(Default)]
pub(crate) struct Foreign {
    pub(crate) readers: FxHashSet<NodeId>,
    /// The fields `readers` read at it: a walk of another field asks
    /// none of their records.
    pub(crate) fields: FxHashSet<Field>,
    pub(crate) witness: Vec<(Field, Reader)>,
}

/// A read of `x`'s record or of a reader's anchored at `x`, as the walks
/// ask it: its anchor `x` and whether it counts `x`'s own definition.
fn at_x(x: NodeId, me: NodeId, rd: &ReadRec) -> Option<(Field, bool)> {
    match *rd.kind() {
        ReadKind::Field { f, at: Anchor::Me } if me == x => Some((f, false)),
        ReadKind::Field {
            f,
            at: Anchor::Before(a),
        } if a == x => Some((f, false)),
        ReadKind::Field {
            f,
            at: Anchor::AfterOwn(a),
        } if a == x => Some((f, true)),
        _ => None,
    }
}

/// Each reader of `f` (of every field, None) anchored at node `x`, as a
/// reader record (its node, its record's serial, anchor `x`, path,
/// answer): `x`'s own reads at itself, its foreign readers' reads at it,
/// and its live witnesses. Under `x`'s segment's lock (any guard of it),
/// the nodes' locks taken one at a time.
pub(crate) fn readers_at(eng: &Engine, x: NodeId, f: Option<Field>, out: &mut dyn FnMut(Field, Reader)) {
    readers_at_while(eng, x, f, &mut || true, out);
}

/// [`readers_at`] while `go`, asked before each foreign reader's record,
/// says to; whether it came to the end.
fn readers_at_while(
    eng: &Engine,
    x: NodeId,
    f: Option<Field>,
    go: &mut dyn FnMut() -> bool,
    out: &mut dyn FnMut(Field, Reader),
) -> bool {
    let n = eng.node(x);
    of_record(eng, x, x, f, out);
    if !n.has_foreign.load(std::sync::atomic::Ordering::Acquire) {
        return true;
    }
    let (foreign, witness) = {
        let fo = n.foreign.lock();
        if fo.readers.is_empty() && fo.witness.is_empty() {
            return true;
        }
        let rs: Vec<NodeId> = if f.is_none_or(|f| fo.fields.contains(&f)) {
            fo.readers.iter().copied().collect()
        } else {
            Vec::new()
        };
        let ws: Vec<(Field, Reader)> = fo
            .witness
            .iter()
            .filter(|(g, r)| f.is_none_or(|f| f == *g) && crate::segment::live(eng, r.node(), r.serial))
            .copied()
            .collect();
        (rs, ws)
    };
    for r in foreign {
        if r != x {
            if !go() {
                return false;
            }
            of_record(eng, x, r, f, out);
        }
    }
    for (g, r) in witness {
        out(g, r);
    }
    true
}

/// [`readers_at`] for the record of node `me`.
fn of_record(eng: &Engine, x: NodeId, me: NodeId, f: Option<Field>, out: &mut dyn FnMut(Field, Reader)) {
    let Some(rn) = eng.placed_node(me) else { return };
    let last = rn.last.lock();
    let Some(r) = last.as_ref().filter(|r| !r.provisional) else {
        return;
    };
    // (a read its record keeps as filed stands from the node's floor on,
    // as its reader record did (`commit::FILED`, `segment::live`): the
    // record a commit that kept it installs comes before that commit's
    // serial, and a walk between the two must still find the reader, so
    // that the commit, re-asked, checks what it kept (`Node::asked`). Its
    // own new reads it checks in any case)
    let floor = crate::commit::FILED | rn.filed_floor.load(std::sync::atomic::Ordering::Acquire);
    let mut prev: Option<ReadRec> = None;
    let mut each = |rd: ReadRec| {
        // (a read made again with the same answer is one reader: the
        // record's reads come sorted, its copies side by side)
        if prev.is_some_and(|p| p.key() == rd.key() && p.seen() == rd.seen()) {
            return;
        }
        prev = Some(rd);
        if let Some((g, inclusive)) = at_x(x, me, &rd) {
            let serial = if rd.filed() { floor } else { r.serial };
            out(g, Reader::new(me, serial, x, inclusive, rd.path(), rd.seen()));
        }
    };
    match f {
        Some(f) => r.reads.of_field(f).for_each(&mut each),
        None => r.reads.iter().for_each(&mut each),
    }
}

/// The fields read at a segment's nodes now, with their nodes' bits,
/// and those read through a derived path: what its `guarded` and
/// `derived` sets are after a recount. None: `go` said to stop.
fn fields_of(eng: &Engine, inner: &Inner, go: &mut dyn FnMut() -> bool) -> Option<(Guarded, Guarded)> {
    let (mut s, mut d) = (Guarded::default(), Guarded::default());
    for &x in inner.nodes.values() {
        if !go() || !file_at_while(eng, x, &mut s, &mut d, go, &mut |_| ()) {
            return None;
        }
    }
    Some((s, d))
}

/// The fields read at node `x` filed in a segment's sets (`guarded` and
/// `derived`), with its bit; the fields new to `guarded`.
pub(crate) fn file_at(eng: &Engine, x: NodeId, g: &mut Guarded, d: &mut Guarded) -> Vec<Field> {
    let mut first = Vec::new();
    file_at_while(eng, x, g, d, &mut || true, &mut |f| first.push(f));
    first
}

/// [`file_at`] while `go` says to, each field new to `guarded` told to
/// `first`; whether it came to the end.
fn file_at_while(
    eng: &Engine,
    x: NodeId,
    g: &mut Guarded,
    d: &mut Guarded,
    go: &mut dyn FnMut() -> bool,
    first: &mut dyn FnMut(Field),
) -> bool {
    readers_at_while(eng, x, None, go, &mut |f, r| {
        if crate::segment::guard_insert(g, f, x) {
            first(f);
        }
        if crate::read::finds_fields(eng, r.path()) {
            crate::segment::guard_insert(d, f, x);
        }
    })
}

/// Its `guarded` set counted again from its nodes: the fields that left
/// it, and those that entered it (a node moved in), for the field index.
pub(crate) fn recount(eng: &Engine, inner: &mut Inner) -> (Vec<Field>, Vec<Field>) {
    recount_while(eng, inner, &mut || true).expect("never stopped")
}

/// [`recount`] while `go` says to; None: stopped, nothing changed.
pub(crate) fn recount_while(
    eng: &Engine,
    inner: &mut Inner,
    go: &mut dyn FnMut() -> bool,
) -> Option<(Vec<Field>, Vec<Field>)> {
    let (now, derived) = fields_of(eng, inner, go)?;
    let gone: Vec<Field> = inner.guarded.keys().filter(|f| !now.contains_key(f)).copied().collect();
    let new: Vec<Field> = now.keys().filter(|f| !inner.guarded.contains_key(f)).copied().collect();
    inner.guarded = now;
    inner.derived = derived;
    inner.replaced = 0;
    Some((gone, new))
}

/// The reads of node `r`'s record at node `x`, as reader records.
pub(crate) fn record_reads_at(eng: &Engine, x: NodeId, r: NodeId, out: &mut dyn FnMut(Field, Reader)) {
    of_record(eng, x, r, None, out);
}
