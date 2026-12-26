//! An earlier build's seeds as bytes (docs/spec-seeded-reads.md): per
//! node key ([`phitex_defuse::Engine::seed_key`]), the definitions its
//! last committed run made and its output, kept per document beside the
//! node records and given to the next process's first build of it.
//!
//! The bytes: a magic; the field names; the values as a table in which
//! each distinct value is written once, a list or a sequence by its
//! elements' places in the table (the boxes the runs define share most
//! of their parts); then per key its definitions (name, value) and its
//! output. A build reads only the keys of the nodes it makes, and makes
//! a value in its store only when a seed names it ([`Index::seed`]).

use std::sync::Arc;

use phitex_defuse::{Brackets, Field, FxHashMap, Locality, Seed, Value, ValueId, Values};

const MAGIC: &[u8; 8] = b"PXSEED02";
pub(crate) const NONE: u32 = u32::MAX;

const T_UNIT: u8 = 0;
const T_BOOL: u8 = 1;
const T_INT: u8 = 2;
const T_STR: u8 = 3;
const T_LIST: u8 = 4;
const T_NIL: u8 = 5;
const T_SEQ: u8 = 6;

/// The values' table being written: each distinct value's place.
pub(crate) struct Table<'a> {
    v: &'a Values,
    at: FxHashMap<ValueId, u32>,
    pub(crate) out: Vec<u8>,
    pub(crate) n: u32,
}

impl<'a> Table<'a> {
    pub(crate) fn new(v: &'a Values) -> Table<'a> {
        Table {
            v,
            at: FxHashMap::default(),
            out: Vec::new(),
            n: 0,
        }
    }

    /// `x`'s place, written after its elements' where new.
    pub(crate) fn put(&mut self, x: ValueId) -> u32 {
        if let Some(&i) = self.at.get(&x) {
            return i;
        }
        // (iterative: a sequence of a whole document's items nests no
        // deeper than its rope, a list's elements as deep as the value)
        let mut stack: Vec<(ValueId, bool)> = vec![(x, false)];
        while let Some((y, done)) = stack.pop() {
            if self.at.contains_key(&y) {
                continue;
            }
            let val = self.v.get(y);
            let elems: Vec<ValueId> = match &*val {
                Value::List(xs) => xs.to_vec(),
                Value::Seq(_) => self.v.seq_to_vec(y),
                _ => Vec::new(),
            };
            if !done {
                stack.push((y, true));
                for &e in elems.iter().rev() {
                    if !self.at.contains_key(&e) {
                        stack.push((e, false));
                    }
                }
                continue;
            }
            match &*val {
                Value::Unit => self.out.push(T_UNIT),
                Value::Bool(b) => {
                    self.out.push(T_BOOL);
                    self.out.push(u8::from(*b));
                }
                Value::Int(i) => {
                    self.out.push(T_INT);
                    self.out.extend_from_slice(&i.to_le_bytes());
                }
                Value::Str(s) => {
                    self.out.push(T_STR);
                    put_u32(&mut self.out, len32(s.len()));
                    self.out.extend_from_slice(s.as_bytes());
                }
                Value::Nil => self.out.push(T_NIL),
                Value::List(_) | Value::Seq(_) => {
                    self.out.push(if matches!(&*val, Value::List(_)) {
                        T_LIST
                    } else {
                        T_SEQ
                    });
                    put_u32(&mut self.out, len32(elems.len()));
                    for e in &elems {
                        let i = self.at[e];
                        put_u32(&mut self.out, i);
                    }
                }
            }
            self.at.insert(y, self.n);
            self.n += 1;
        }
        self.at[&x]
    }
}

pub(crate) fn len32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

pub(crate) fn put_u32(out: &mut Vec<u8>, x: u32) {
    out.extend_from_slice(&x.to_le_bytes());
}

/// The seeds as bytes.
pub(crate) fn encode(v: &Values, seeds: &[(u64, Seed)]) -> Vec<u8> {
    let mut t = Table::new(v);
    let mut names: FxHashMap<Field, u32> = FxHashMap::default();
    let mut name_bytes: Vec<u8> = Vec::new();
    let mut entries: Vec<u8> = Vec::new();
    for (k, s) in seeds {
        entries.extend_from_slice(&k.to_le_bytes());
        put_u32(&mut entries, len32(s.defs.len()));
        for &(f, x, loc) in &s.defs {
            let n = names.len();
            let ni = *names.entry(f).or_insert_with(|| {
                let name = crate::val::field_name(v, f);
                put_u32(&mut name_bytes, len32(name.len()));
                name_bytes.extend_from_slice(name.as_bytes());
                len32(n)
            });
            put_u32(&mut entries, ni);
            put_u32(&mut entries, t.put(x));
            entries.push(loc_byte(loc));
        }
        match s.brackets {
            None => entries.extend_from_slice(&[0, 0, 0, 0]),
            Some(b) => entries.extend_from_slice(&[1, b.closes, b.opens, u8::from(b.before)]),
        }
        put_u32(&mut entries, s.output.map_or(NONE, |x| t.put(x)));
    }
    let mut out =
        Vec::with_capacity(MAGIC.len() + name_bytes.len() + t.out.len() + entries.len() + 16);
    out.extend_from_slice(MAGIC);
    put_u32(&mut out, len32(names.len()));
    out.extend_from_slice(&name_bytes);
    put_u32(&mut out, t.n);
    out.extend_from_slice(&t.out);
    put_u32(&mut out, len32(seeds.len()));
    out.extend_from_slice(&entries);
    out
}

/// A reader of bytes.
pub(crate) struct Rd<'a>(pub(crate) &'a [u8], pub(crate) usize);

impl Rd<'_> {
    pub(crate) fn u8(&mut self) -> Option<u8> {
        let x = *self.0.get(self.1)?;
        self.1 += 1;
        Some(x)
    }
    pub(crate) fn u32(&mut self) -> Option<u32> {
        let b = self.0.get(self.1..self.1 + 4)?;
        self.1 += 4;
        Some(u32::from_le_bytes(b.try_into().ok()?))
    }
    pub(crate) fn u64(&mut self) -> Option<u64> {
        let b = self.0.get(self.1..self.1 + 8)?;
        self.1 += 8;
        Some(u64::from_le_bytes(b.try_into().ok()?))
    }
    pub(crate) fn skip(&mut self, n: usize) -> Option<()> {
        (self.1 + n <= self.0.len()).then(|| self.1 += n)
    }
}

/// The seeds' bytes indexed: where each name, value and key's entry
/// begins. Made once a build, in one pass over the bytes, nothing
/// decoded; a seed's values are made in the store when its node is.
pub(crate) struct Index {
    bytes: Arc<[u8]>,
    names: Vec<(u32, u32)>,
    vals: Vec<u32>,
    keys: FxHashMap<u64, u32>,
}

/// The index of `bytes`; none for bytes that are not seeds (another
/// encoding, cut short).
pub(crate) fn index(bytes: Vec<u8>) -> Option<Index> {
    let bytes: Arc<[u8]> = bytes.into();
    let mut r = Rd(&bytes, 0);
    if r.0.get(..MAGIC.len())? != MAGIC {
        return None;
    }
    r.1 = MAGIC.len();
    let nn = r.u32()?;
    let mut names = Vec::with_capacity(nn as usize);
    for _ in 0..nn {
        let l = r.u32()?;
        names.push((len32(r.1), l));
        r.skip(l as usize)?;
    }
    let nv = r.u32()?;
    let mut vals = Vec::with_capacity(nv as usize);
    for _ in 0..nv {
        vals.push(len32(r.1));
        skip_value(&mut r)?;
    }
    let ne = r.u32()?;
    let mut keys = FxHashMap::default();
    keys.reserve(ne as usize);
    for _ in 0..ne {
        let k = r.u64()?;
        keys.insert(k, len32(r.1));
        let nd = r.u32()?;
        r.skip(9 * nd as usize + 8)?;
    }
    (r.1 == bytes.len()).then_some(Index {
        bytes,
        names,
        vals,
        keys,
    })
}

impl Index {
    /// The seed under key `k`, its values made in `v`.
    pub(crate) fn seed(&self, v: &Values, k: u64) -> Option<Seed> {
        self.seed_with(v, k, &mut FxHashMap::default())
    }

    fn seed_with(&self, v: &Values, k: u64, memo: &mut FxHashMap<u32, ValueId>) -> Option<Seed> {
        let &at = self.keys.get(&k)?;
        let mut r = Rd(&self.bytes, at as usize);
        let nd = r.u32()?;
        let mut defs = Vec::with_capacity(nd as usize);
        for _ in 0..nd {
            let (ni, vi, lb) = (r.u32()?, r.u32()?, r.u8()?);
            let &(o, l) = self.names.get(ni as usize)?;
            let name = std::str::from_utf8(self.bytes.get(o as usize..(o + l) as usize)?).ok()?;
            defs.push((v.field(name), self.value(v, vi, memo)?, byte_loc(lb)));
        }
        let (has, closes, opens, before) = (r.u8()?, r.u8()?, r.u8()?, r.u8()?);
        let brackets = (has != 0).then_some(Brackets {
            closes,
            opens,
            before: before != 0,
        });
        let o = r.u32()?;
        let output = if o == NONE {
            None
        } else {
            Some(self.value(v, o, memo)?)
        };
        Some(Seed {
            defs,
            brackets,
            output,
        })
    }

    /// Value `i` of the table made in `v`.
    fn value(&self, v: &Values, i: u32, memo: &mut FxHashMap<u32, ValueId>) -> Option<ValueId> {
        let memo = std::cell::RefCell::new(memo);
        value_at(
            &self.bytes,
            &self.vals,
            v,
            i,
            &|k| memo.borrow().get(&k).copied(),
            &|k, x| {
                memo.borrow_mut().insert(k, x);
            },
        )
    }
}

/// One value of the table passed over.
pub(crate) fn skip_value(r: &mut Rd<'_>) -> Option<()> {
    match r.u8()? {
        T_UNIT | T_NIL => Some(()),
        T_BOOL => r.skip(1),
        T_INT => r.skip(8),
        T_STR => {
            let l = r.u32()?;
            r.skip(l as usize)
        }
        T_LIST | T_SEQ => {
            let l = r.u32()?;
            r.skip(4 * l as usize)
        }
        _ => None,
    }
}

/// Value `i` of the table in `bytes`, each value where `vals` says, made in
/// `v`: `had` gives those made before, `made` takes each made.
pub(crate) fn value_at(
    bytes: &[u8],
    vals: &[u32],
    v: &Values,
    i: u32,
    had: &dyn Fn(u32) -> Option<ValueId>,
    made: &dyn Fn(u32, ValueId),
) -> Option<ValueId> {
    if let Some(x) = had(i) {
        return Some(x);
    }
    // (iterative, elements first, as written)
    let mut stack: Vec<(u32, bool)> = vec![(i, false)];
    while let Some((j, done)) = stack.pop() {
        if had(j).is_some() {
            continue;
        }
        let mut r = Rd(bytes, *vals.get(j as usize)? as usize);
        let tag = r.u8()?;
        let x = match tag {
            T_UNIT => ValueId::UNIT,
            T_NIL => ValueId::NIL,
            T_BOOL => v.bool(r.u8()? != 0),
            T_INT => v.int(r.u64()?.cast_signed()),
            T_STR => {
                let l = r.u32()? as usize;
                v.str(std::str::from_utf8(r.0.get(r.1..r.1 + l)?).ok()?)
            }
            T_LIST | T_SEQ => {
                let l = r.u32()?;
                let mut es = Vec::new();
                for _ in 0..l {
                    // (written after its elements: none is of itself)
                    es.push(r.u32().filter(|&e| e < j)?);
                }
                if !done {
                    stack.push((j, true));
                    stack.extend(
                        es.iter()
                            .filter(|&&e| had(e).is_none())
                            .map(|&e| (e, false)),
                    );
                    continue;
                }
                let xs: Vec<ValueId> = es.iter().map(|&e| had(e)).collect::<Option<_>>()?;
                if tag == T_LIST {
                    v.list(xs)
                } else {
                    seq_of(v, &xs)
                }
            }
            _ => return None,
        };
        made(j, x);
    }
    had(i)
}

/// The sequence of `xs`, balanced.
fn seq_of(v: &Values, xs: &[ValueId]) -> ValueId {
    match xs {
        [] => ValueId::NIL,
        [x] => v.seq_unit(*x),
        _ => {
            let (a, b) = xs.split_at(xs.len() / 2);
            v.seq_concat(seq_of(v, a), seq_of(v, b))
        }
    }
}

/// Whether this process writes or reads a file of starts (a measure's): its
/// values name others for every build (`Values::name_across`), dearer to make,
/// and it saves and loads no graph (`phitex_live::graph::env`).
pub(crate) fn across() -> bool {
    crate::exec::env_str!("PHITEX_STARTS_OUT").is_some()
        || crate::exec::env_str!("PHITEX_STARTS_IN").is_some()
}

/// A symbol as [`crate::defer::SymTable::snapshot`] has it.
pub(crate) type Symbol = (i32, u64, i32, Option<(Box<str>, Box<str>)>);

/// The symbols as a value ([`syms_of`]): a macro holds a symbol by its
/// number, which a build gives in the order its runs meet them.
pub(crate) fn syms_value(v: &Values, syms: &[Symbol]) -> ValueId {
    let syms = syms.iter().map(|(reg, node, j, name)| {
        let mut e = vec![
            v.int(i64::from(*reg)),
            v.int(node.cast_signed()),
            v.int(i64::from(*j)),
        ];
        e.extend(name.iter().flat_map(|(a, b)| [v.str(a), v.str(b)]));
        v.list(e)
    });
    v.list(syms.collect())
}

/// The symbols of [`syms_value`].
pub(crate) fn syms_of(v: &Values, x: ValueId) -> Vec<Symbol> {
    let small = |x: ValueId| v.as_int(x).and_then(|i| i32::try_from(i).ok());
    crate::val::list_of(v, x)
        .into_iter()
        .filter_map(|e| {
            let e = crate::val::list_of(v, e);
            let name = match e.get(3..5) {
                Some(&[a, b]) => Some((v.as_str(a)?.into(), v.as_str(b)?.into())),
                _ => None,
            };
            let node = v.as_int(*e.get(1)?)?.cast_unsigned();
            Some((small(*e.first()?)?, node, small(*e.get(2)?)?, name))
        })
        .collect()
}

/// A locality as a byte: 0 local, 1 global, 2 the scope the node opens
/// last, 3 + k the k-th it opens.
fn loc_byte(l: Locality) -> u8 {
    match l {
        Locality::Local => 0,
        Locality::Global => 1,
        Locality::Scope => 2,
        Locality::ScopeAt(k) => k.saturating_add(3),
    }
}

fn byte_loc(b: u8) -> Locality {
    match b {
        0 => Locality::Local,
        1 => Locality::Global,
        2 => Locality::Scope,
        k => Locality::ScopeAt(k - 3),
    }
}

/// The fields no seed carries ([`phitex_defuse::Engine::set_unseeded`]):
/// a piece's use by the page layer (`pages:`, [`crate::pages`]) and its
/// continuation at a cut (`cont:`, [`crate::pages::piece::cont_field`]),
/// which are of where its run was cut, settled by the page layer's runs.
pub(crate) const UNSEEDED: [&str; 2] = ["pages:", "cont:"];
