//! A build's starts as bytes (docs/spec-settled-checks.md): the state each
//! node of its text began from in the end, by which the next clean build of a
//! like text runs its nodes before the text above them has run
//! ([`phitex_defuse::Engine::set_starts`]). Kept per document beside its
//! graph, and of use where that is not: made by another version of the
//! engine, removed, or of a format since built anew. Nothing here is trusted:
//! a start that is wrong costs a run.
//!
//! The bytes: [`MAGIC`] and the parts' hashes ([`HEAD`]); the names of the fields; the values, each once, a
//! list by its elements' places (`crate::seeds::Table`); what the build's read
//! back fields ended on; the nodes' ids by their names
//! ([`phitex_defuse::NamedId`]) and where in its file each piece of text
//! stood; the symbols by number; each distinct triple of a field, its value
//! and the node that defined it; and each node's start, its triples by place
//! (the nodes of one text share most of what they read: 1.2 M reads of
//! amsldoc's are 0.2 M triples). A build goes over the bytes once, and makes a
//! node's start, and the values in it no other had, as the node begins, on the
//! worker that runs it.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use phitex_defuse::{
    Defined, Engine, Field, FxHashMap, NamedId, NodeId, OpId, Start, Starts, ValueId, Values,
};

use crate::seeds::{NONE, Rd, Symbol, Table, len32, put_u32};
use crate::val::{field_name, int_of, list_of};

/// Any change of what the bytes say, or of what a value or a field means to
/// the engine, needs no other magic: a start it makes wrong is found so.
/// One of how they are laid out does.
const MAGIC: &[u8; 8] = b"PXSTART2";

/// The bytes before the payload: the magic; the length of its first part, the
/// names to the symbols; and each part's hash, seeded [`SUM`]. A build on one
/// thread takes no node's start, and goes over the first part alone.
const HEAD: usize = MAGIC.len() + 24;
const SUM: u64 = 0x7374_6172_7473;

/// What a build leaves ([`encode`]).
pub(crate) struct Left {
    pub(crate) starts: Vec<(u64, Start)>,
    pub(crate) finals: Vec<(Field, Option<ValueId>)>,
    pub(crate) ids: (Vec<NamedId>, u64),
    pub(crate) syms: Vec<Symbol>,
    /// Where the text of each piece of a file's begins ([`place`]).
    pub(crate) places: Vec<(u64, i64)>,
}

impl Left {
    pub(crate) fn of(eng: &Engine, syms: Vec<Symbol>) -> Left {
        let ids = eng.ids_out();
        let v = eng.values();
        let place_of = |id: u64| Some((id, place(v, &eng.node_info(NodeId::from_raw(id))?.args)?));
        Left {
            starts: eng.starts_out(),
            finals: eng.finals_out(),
            places: ids.0.iter().filter_map(|x| place_of(x.2)).collect(),
            ids,
            syms,
        }
    }
}

/// The byte of its file the text of a node with `args` begins at: its first
/// line's (`crate::run::slice_args_in_file`).
fn place(v: &Values, args: &[ValueId]) -> Option<i64> {
    let xs = list_of(v, *list_of(v, *args.first()?).first()?);
    is_line(v, &xs).then(|| int_of(v, xs[LINE_AT]))
}

/// Where a line's frame says at which byte of its file it is.
const LINE_AT: usize = 6;

fn is_line(v: &Values, xs: &[ValueId]) -> bool {
    xs.len() > LINE_AT && v.with_str(xs[0], |k| k == "s") == Some(true)
}

struct Out<'a> {
    v: &'a Values,
    vals: Table<'a>,
    names: FxHashMap<Field, u32>,
    name_bytes: Vec<u8>,
    triples: FxHashMap<(Field, Defined), u32>,
    /// Definer, name, value.
    triple_rows: Vec<[u32; 3]>,
}

impl Out<'_> {
    fn name(&mut self, f: Field) -> u32 {
        let n = len32(self.names.len());
        *self.names.entry(f).or_insert_with(|| {
            let name = field_name(self.v, f);
            put_u32(&mut self.name_bytes, len32(name.len()));
            self.name_bytes.extend_from_slice(name.as_bytes());
            n
        })
    }

    fn val(&mut self, x: Option<ValueId>) -> u32 {
        x.map_or(NONE, |x| self.vals.put(x))
    }

    fn triple(&mut self, f: Field, (x, by): Defined) -> u32 {
        if let Some(&i) = self.triples.get(&(f, (x, by))) {
            return i;
        }
        let (n, y) = (self.name(f), self.val(x));
        self.triple_rows.push([id32(by), n, y]);
        let i = len32(self.triples.len());
        self.triples.insert((f, (x, by)), i);
        i
    }
}

fn id32(n: Option<NodeId>) -> u32 {
    n.map_or(NONE, |n| u32::try_from(n.raw()).unwrap_or(NONE))
}

fn node32(x: u32) -> Option<NodeId> {
    (x != NONE).then(|| NodeId::from_raw(u64::from(x)))
}

pub(crate) fn encode(v: &Values, left: &Left) -> Vec<u8> {
    let mut o = Out {
        v,
        vals: Table::new(v),
        names: FxHashMap::default(),
        name_bytes: Vec::new(),
        triples: FxHashMap::default(),
        triple_rows: Vec::new(),
    };
    let mut rest = Vec::new();
    put_u32(&mut rest, len32(left.finals.len()));
    for &(f, x) in &left.finals {
        let (n, y) = (o.name(f), o.val(x));
        put_u32(&mut rest, n);
        put_u32(&mut rest, y);
    }
    let small = |x: u64| u32::try_from(x).unwrap_or(NONE);
    put_u32(&mut rest, small(left.ids.1));
    put_u32(&mut rest, len32(left.ids.0.len()));
    for &(placer, name, id) in &left.ids.0 {
        put_u32(&mut rest, small(placer));
        rest.extend_from_slice(&name.to_le_bytes());
        put_u32(&mut rest, small(id));
    }
    put_u32(&mut rest, len32(left.places.len()));
    for &(id, at) in &left.places {
        put_u32(&mut rest, small(id));
        put_u32(&mut rest, u32::try_from(at).unwrap_or(NONE));
    }
    let syms = crate::seeds::syms_value(v, &left.syms);
    let syms = o.val(Some(syms));
    put_u32(&mut rest, syms);
    let mut starts = Vec::new();
    for (id, s) in &left.starts {
        put_u32(&mut starts, small(*id));
        if s.is_claimed() {
            put_u32(&mut starts, NONE);
            continue;
        }
        put_u32(&mut starts, len32(s.len()));
        for (f, x) in s.iter() {
            let i = o.triple(f, x);
            put_u32(&mut starts, i);
        }
        let at: Vec<_> = s.iter_at().collect();
        put_u32(&mut starts, len32(at.len()));
        for (f, n, own, x) in at {
            let i = o.triple(f, x);
            put_u32(&mut starts, i);
            put_u32(&mut starts, id32(Some(n)));
            starts.push(u8::from(own));
        }
    }
    let mut out = Vec::with_capacity(
        o.name_bytes.len()
            + o.vals.out.len()
            + rest.len()
            + 16 * o.triple_rows.len()
            + starts.len()
            + 64,
    );
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&[0; HEAD - MAGIC.len()]);
    put_u32(&mut out, len32(o.names.len()));
    out.extend_from_slice(&o.name_bytes);
    put_u32(&mut out, o.vals.n);
    out.extend_from_slice(&o.vals.out);
    out.extend_from_slice(&rest);
    let first = out.len();
    put_u32(&mut out, len32(o.triple_rows.len()));
    out.extend(o.triple_rows.iter().flatten().flat_map(|x| x.to_le_bytes()));
    // (by definer, for [`Kept::moved`])
    let mut by: Vec<u32> = (0..len32(o.triple_rows.len())).collect();
    by.sort_unstable_by_key(|&i| (o.triple_rows[i as usize][0], i));
    out.extend(by.iter().flat_map(|x| x.to_le_bytes()));
    put_u32(&mut out, len32(left.starts.len()));
    out.extend_from_slice(&starts);
    let hashes = [&out[HEAD..first], &out[first..]].map(|x| phitex_defuse::hash_bytes(SUM, x));
    let said = [(first - HEAD) as u64, hashes[0], hashes[1]];
    for (to, x) in out[MAGIC.len()..HEAD]
        .as_chunks_mut::<8>()
        .0
        .iter_mut()
        .zip(said)
    {
        to.copy_from_slice(&x.to_le_bytes());
    }
    out
}

/// The bytes gone over: where each name, value, triple and start is, and what
/// was made of them so far.
pub(crate) struct Kept {
    bytes: Arc<[u8]>,
    names: Vec<u32>,
    vals: Vec<u32>,
    triples: usize,
    n_triples: usize,
    starts: FxHashMap<u32, u32>,
    places: FxHashMap<u32, i64>,
    finals: Vec<(u32, u32)>,
    ids: (Vec<NamedId>, u64),
    syms: u32,
    /// The value made of each, its raw id plus one, and of each name.
    made: Vec<AtomicU64>,
    made_names: Vec<AtomicU64>,
    /// What each node left of a field that some node read, by field, once the
    /// table is made ([`Kept::warm`]).
    left: std::sync::OnceLock<FxHashMap<Field, Vec<Defined>>>,
}

/// `nodes`: with the nodes' starts, or for what the build ended on alone.
pub(crate) fn index(bytes: Arc<[u8]>, nodes: bool) -> Option<Kept> {
    let mut r = Rd(&bytes, 0);
    if r.0.get(..MAGIC.len())? != MAGIC {
        return None;
    }
    // (what is no start costs a run; what is no node's id, or no length, is not
    // to be met: a file with a byte lost is none)
    r.1 = MAGIC.len();
    let first = HEAD.checked_add(usize::try_from(r.u64()?).ok()?)?;
    let hashes = [r.u64()?, r.u64()?];
    let holds = |x: &[u8], sum: u64| phitex_defuse::hash_bytes(SUM, x) == sum;
    if !holds(r.0.get(HEAD..first)?, hashes[0]) || nodes && !holds(r.0.get(first..)?, hashes[1]) {
        return None;
    }
    let many = |r: &mut Rd<'_>| -> Option<usize> {
        // (no more of anything than there are bytes: a length gone wrong
        // reserves nothing)
        r.u32().map(|n| n as usize).filter(|&n| n <= r.0.len())
    };
    let nn = many(&mut r)?;
    let mut names = Vec::with_capacity(nn);
    for _ in 0..nn {
        names.push(len32(r.1));
        let l = r.u32()?;
        r.skip(l as usize)?;
    }
    let nv = many(&mut r)?;
    let mut vals = Vec::with_capacity(nv);
    for _ in 0..nv {
        vals.push(len32(r.1));
        crate::seeds::skip_value(&mut r)?;
    }
    let nf = many(&mut r)?;
    let mut finals = Vec::with_capacity(nf);
    for _ in 0..nf {
        finals.push((r.u32()?, r.u32()?));
    }
    let had = u64::from(r.u32()?);
    let ni = many(&mut r)?;
    let mut ids = Vec::with_capacity(ni);
    for _ in 0..ni {
        ids.push((u64::from(r.u32()?), r.u64()?, u64::from(r.u32()?)));
    }
    let np = many(&mut r)?;
    let mut places = FxHashMap::default();
    places.reserve(np);
    for _ in 0..np {
        places.insert(r.u32()?, i64::from(r.u32()?));
    }
    let syms = r.u32()?;
    (r.1 == first).then_some(())?;
    let nt = if nodes { many(&mut r)? } else { 0 };
    let triples = r.1;
    r.skip(16 * nt)?;
    let ns = if nodes { many(&mut r)? } else { 0 };
    let mut starts = FxHashMap::default();
    starts.reserve(ns);
    for _ in 0..ns {
        let id = r.u32()?;
        starts.insert(id, len32(r.1));
        let n = r.u32()?;
        if n != NONE {
            r.skip(4 * n as usize)?;
            let at = r.u32()?;
            r.skip(9 * at as usize)?;
        }
    }
    (!nodes || r.1 == bytes.len()).then_some(())?;
    let zeros = |n: usize| (0..n).map(|_| AtomicU64::new(0)).collect();
    Some(Kept {
        made: zeros(nv),
        made_names: zeros(nn),
        left: std::sync::OnceLock::new(),
        names,
        vals,
        triples,
        n_triples: nt,
        starts,
        places,
        finals,
        ids: (ids, had),
        syms,
        bytes,
    })
}

impl Kept {
    pub(crate) fn ids(&self) -> (&[NamedId], u64) {
        (&self.ids.0, self.ids.1)
    }

    /// The table's values and names made in `v` on `threads` threads, each once,
    /// in the table's order: an element before the lists of it. Made as the
    /// nodes ask, the state the preamble leaves, which every start of the text
    /// after it is made of, was made by each worker at once (acm, six of them for
    /// 90 ms, none running a node).
    /// Each part beside no collection ([`Engine::beside`]), and none once the
    /// evaluation is over.
    pub(crate) fn warm(&self, eng: &Engine, threads: usize) {
        const PART: usize = 512;
        let v = eng.values();
        let mut fan = crate::exec::Inner(threads);
        let (vals, names) = (self.vals.len(), self.names.len());
        let part = |i: usize, n: usize| (i * PART..((i + 1) * PART).min(n)).map(len32);
        // (each part beside no collection, none once the evaluation is over)
        let made = |f: &mut dyn FnMut()| {
            eng.beside(|| {
                let on = eng.starts_on();
                if on {
                    f();
                }
                on
            })
        };
        crate::exec::Fan::for_each(&mut fan, names.div_ceil(PART), &|i| {
            made(&mut || {
                part(i, names).for_each(|k| {
                    let _ = self.field(v, k);
                });
            });
        });
        crate::exec::Fan::for_each(&mut fan, vals.div_ceil(PART), &|i| {
            made(&mut || {
                part(i, vals).for_each(|k| {
                    let _ = self.value(v, k);
                });
            });
        });
        let mut left: FxHashMap<Field, Vec<Defined>> = FxHashMap::default();
        for i in 0..self.n_triples.div_ceil(PART) {
            let on = made(&mut || {
                for i in part(i, self.n_triples) {
                    if let Some((f, x)) = self.triple(v, i).filter(|x| x.1.1.is_some()) {
                        left.entry(f).or_default().push(x);
                    }
                }
            });
            if !on {
                return;
            }
        }
        let _ = self.left.set(left);
    }

    pub(crate) fn syms(&self, v: &Values) -> Vec<Symbol> {
        self.value(v, self.syms)
            .map_or_else(Vec::new, |x| crate::seeds::syms_of(v, x))
    }

    pub(crate) fn finals(&self, v: &Values) -> Vec<(Field, Option<ValueId>)> {
        self.finals
            .iter()
            .filter_map(|&(n, x)| Some((self.field(v, n)?, self.opt(v, x)?)))
            .collect()
    }

    /// The `i`-th triple in the order of their definers.
    fn by_definer(&self, i: usize) -> Option<(u32, u32)> {
        let i = Rd(&self.bytes, self.triples + 12 * self.n_triples + 4 * i).u32()?;
        Some((i, Rd(&self.bytes, self.triples + 12 * i as usize).u32()?))
    }

    /// The start of the node of id `n` with `args`, and the text of its file
    /// moved since: what is left of a piece's lines ([`cont_moved`]) says
    /// where in the file they are.
    fn start_of(&self, eng: &Engine, n: NodeId, args: &[ValueId]) -> Option<Arc<Start>> {
        let v = eng.values();
        let &at = self.starts.get(&u32::try_from(n.raw()).ok()?)?;
        let mut r = Rd(&self.bytes, at as usize);
        let k = r.u32()?;
        if k == NONE {
            return Some(Arc::new(Start::claimed()));
        }
        let mut own = Vec::with_capacity(k as usize);
        for _ in 0..k {
            own.push(self.triple(v, r.u32()?)?);
        }
        let k = r.u32()?;
        let mut there = Vec::with_capacity(k as usize);
        for _ in 0..k {
            let (f, x) = self.triple(v, r.u32()?)?;
            there.push((f, node32(r.u32()?)?, r.u8()? != 0, x));
        }
        // (a cut piece's rest, `[flags, piece, k]`, reads what the cut left)
        if let [_, piece, _] = *args
            && let Some(by) = self.moved_by(eng, int_of(v, piece)).filter(|&by| by != 0)
        {
            for (f, x) in &mut own {
                if v.with_str(f.0, |s| s.starts_with("cont:")) == Some(true) {
                    x.0 = x.0.map(|x| cont_moved(v, x, by));
                }
            }
        }
        Some(Arc::new(Start::defined(own).with_at(there)))
    }

    /// How far the text of node `n`, or of the piece it is the rest of, has
    /// moved in its file.
    fn moved_by(&self, eng: &Engine, n: i64) -> Option<i64> {
        let v = eng.values();
        let mut n = NodeId::from_raw(u64::try_from(n).ok()?);
        // (a rest's rest, and so on)
        for _ in 0..self.starts.len() {
            let args = eng.node_info(n)?.args;
            if let Some(at) = place(v, &args) {
                return Some(at - self.places.get(&id32(Some(n)))?);
            }
            let [_, piece, _] = args[..] else { return None };
            n = NodeId::from_raw(u64::try_from(int_of(v, piece)).ok()?);
        }
        None
    }

    fn triple(&self, v: &Values, i: u32) -> Option<(Field, Defined)> {
        let mut r = Rd(&self.bytes, self.triples + 12 * i as usize);
        let (by, n, x) = (r.u32()?, r.u32()?, r.u32()?);
        Some((self.field(v, n)?, (self.opt(v, x)?, node32(by))))
    }

    fn field(&self, v: &Values, i: u32) -> Option<Field> {
        let made = self.made_names.get(i as usize)?;
        if let Some(raw) = made.load(Ordering::Acquire).checked_sub(1) {
            return Some(Field(ValueId::from_raw(raw)));
        }
        let mut r = Rd(&self.bytes, *self.names.get(i as usize)? as usize);
        let l = r.u32()? as usize;
        let f = v.field(std::str::from_utf8(self.bytes.get(r.1..r.1 + l)?).ok()?);
        made.store(f.0.raw() + 1, Ordering::Release);
        Some(f)
    }

    /// No value (`NONE`) or the value at `i`; `None`: bytes that say nothing.
    #[allow(
        clippy::option_option,
        reason = "no value is an answer, bad bytes none"
    )]
    fn opt(&self, v: &Values, i: u32) -> Option<Option<ValueId>> {
        if i == NONE {
            return Some(None);
        }
        self.value(v, i).map(Some)
    }

    fn value(&self, v: &Values, i: u32) -> Option<ValueId> {
        crate::seeds::value_at(
            &self.bytes,
            &self.vals,
            v,
            i,
            &|k| {
                let raw = self.made.get(k as usize)?.load(Ordering::Acquire);
                raw.checked_sub(1).map(ValueId::from_raw)
            },
            &|k, x| {
                self.made[k as usize].store(x.raw() + 1, Ordering::Release);
            },
        )
    }
}

impl Starts for Kept {
    fn start(&self, eng: &Engine, n: NodeId, _: OpId, args: &[ValueId]) -> Option<Arc<Start>> {
        self.start_of(eng, n, args)
    }

    fn moved(&self, eng: &Engine, n: NodeId, defs: Vec<(Field, ValueId)>) -> Vec<(Field, ValueId)> {
        let me = id32(Some(n));
        let at = |i: usize| self.by_definer(i).map_or(NONE, |x| x.1);
        let (mut a, mut b) = (0, self.n_triples);
        while a < b {
            let m = usize::midpoint(a, b);
            if at(m) < me { a = m + 1 } else { b = m }
        }
        let mut said: FxHashMap<Field, ValueId> = FxHashMap::default();
        for i in a..self.n_triples {
            let Some((t, _)) = self.by_definer(i).filter(|x| x.1 == me) else {
                break;
            };
            if let Some((f, (Some(x), _))) = self.triple(eng.values(), t) {
                said.insert(f, x);
            }
        }
        defs.into_iter()
            .filter(|(f, x)| said.get(f).is_some_and(|y| y != x))
            .collect()
    }

    fn left(&self, _: &Engine, f: Field) -> &[Defined] {
        self.left
            .get()
            .and_then(|x| x.get(&f))
            .map_or(&[], Vec::as_slice)
    }

    fn roots(&self, keep: &mut dyn FnMut(ValueId)) {
        for m in self.made.iter().chain(&self.made_names) {
            if let Some(raw) = m.load(Ordering::Acquire).checked_sub(1) {
                keep(ValueId::from_raw(raw));
            }
        }
    }
}

/// A cut piece's continuation (`crate::pages::piece::Run::cont_encode`) with
/// its lines `by` bytes further on in their file.
fn cont_moved(v: &Values, x: ValueId, by: i64) -> ValueId {
    let mut c = list_of(v, x);
    let Some(cont) = c.first_mut() else { return x };
    let mut parts = list_of(v, *cont);
    let Some(frames) = parts.first_mut() else {
        return x;
    };
    let moved = list_of(v, *frames).into_iter().map(|f| {
        let mut xs = list_of(v, f);
        if !is_line(v, &xs) {
            return f;
        }
        xs[LINE_AT] = v.int(int_of(v, xs[LINE_AT]) + by);
        v.list(xs)
    });
    *frames = v.list(moved.collect());
    *cont = v.list(parts);
    v.list(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What is written is what is read, in another store; bytes cut short or
    /// changed say nothing and end.
    #[test]
    fn starts_are_read_as_written() {
        let (a, b) = (Values::new(), Values::new());
        let node = |i: u64| Some(NodeId::from_raw(i));
        let of = |v: &Values| {
            let deep = v.list(vec![
                v.int(3),
                v.str("x"),
                v.list(vec![v.str("y"), ValueId::UNIT]),
            ]);
            let f = |n: &str| v.field(n);
            Left {
                starts: vec![
                    (
                        4,
                        Start::defined([
                            (f("p"), (Some(deep), node(2))),
                            (f("q"), (None, None)),
                            (f("r"), (Some(v.int(-1)), node(3))),
                        ])
                        .with_at([(
                            f("p"),
                            NodeId::from_raw(2),
                            true,
                            (Some(deep), node(2)),
                        )]),
                    ),
                    (5, Start::claimed()),
                    (6, Start::defined([(f("p"), (Some(deep), node(2)))])),
                ],
                finals: vec![(f("z"), Some(deep)), (f("w"), None)],
                ids: (vec![(0, 77, 4), (5, u64::MAX, 6)], 9),
                syms: vec![(1, 4, 2, None), (0, 5, 0, Some(("a".into(), "b".into())))],
                places: vec![(4, 100)],
            }
        };
        let bytes = encode(&a, &of(&a));
        let (k, want) = (index(bytes.clone().into(), true).expect("read"), of(&b));
        let eng = Engine::new();
        // (its own store: compared as made there)
        let there = of(eng.values());
        for (id, s) in &there.starts {
            let got = k
                .start_of(&eng, NodeId::from_raw(*id), &[])
                .expect("a start");
            assert_eq!(*got, *s, "node {id}");
        }
        assert!(k.start_of(&eng, NodeId::from_raw(7), &[]).is_none());
        let k = index(bytes.clone().into(), true).expect("read");
        let ends = index(bytes.clone().into(), false).expect("read");
        assert!(ends.start_of(&eng, NodeId::from_raw(4), &[]).is_none());
        for k in [k, ends] {
            assert_eq!(k.finals(&b), want.finals);
            assert_eq!(k.syms(&b), want.syms);
            assert_eq!(k.ids(), (&want.ids.0[..], 9));
        }
        for n in 0..bytes.len() {
            assert!(index(bytes[..n].into(), true).is_none(), "cut at {n}");
            let mut bad = bytes.clone();
            bad[n] ^= 0x41;
            assert!(index(bad.into(), true).is_none(), "changed at {n}");
        }
    }
}
