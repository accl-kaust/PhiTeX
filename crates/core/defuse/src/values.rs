//! Values: immutable, interned, equal when their ids are.
//!
//! Small values live in the id itself: unit, booleans, integers of 61 bits.
//! Strings and lists are interned in an append-only table (`plain`, reads
//! without a lock) found through a hash index sharded by hash, whose shard
//! lock is held for one insert. A collection ([`Values::collect`], with
//! nothing running) frees the lists and sequence nodes no root reaches; a
//! list's slot stays, empty, its index never given again, so an id held
//! past its collection never names another value. A sequence (the monoid of folds) is a rope
//! interned as plain values are, by content: its content hash, a
//! polynomial hash of its elements modulo 2^61 - 1, is its id's payload,
//! a node found there verified by its elements (shared subtrees skipped
//! by id), a different sequence met there probed past (as
//! [`Values::intern_plain`] does): two folds of the same elements made in
//! different shapes are one value, two different ones never are, so a
//! reader's `seen` compares by id.

use std::cell::Cell;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicPtr, AtomicU64, AtomicUsize, Ordering};

use crate::lock::Lock;
use crate::table::Table;

/// A value's id: 3 tag bits and 61 payload bits.
#[derive(Copy, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
#[cfg_attr(feature = "observe", derive(serde::Serialize, serde::Deserialize))]
pub struct ValueId(u64);

const TAG_SHIFT: u32 = 61;
const PAYLOAD: u64 = (1 << TAG_SHIFT) - 1;
const T_UNIT: u64 = 0;
const T_BOOL: u64 = 1;
const T_INT: u64 = 2;
const T_SEQ: u64 = 3;
const T_STR: u64 = 4;
const T_LIST: u64 = 5;
/// An integer that does not fit 61 bits, interned as a plain value.
const T_BIG: u64 = 6;

/// The Mersenne prime 2^61 - 1, the sequence hash's modulus.
const P: u64 = PAYLOAD;
/// The base of the sequence hash.
const B: u64 = 0x0b4b_82e9_7f3d_1a2b % P;

/// Integers kept in the id: 61 bits, two's complement.
const INT_MIN: i64 = -(1 << 60);
const INT_MAX: i64 = (1 << 60) - 1;

impl ValueId {
    /// The unit value `()`.
    pub const UNIT: ValueId = ValueId(T_UNIT << TAG_SHIFT);
    /// The empty sequence.
    pub const NIL: ValueId = ValueId(T_SEQ << TAG_SHIFT);

    /// The id's 64 bits.
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }

    /// The id with these 64 bits.
    #[must_use]
    pub const fn from_raw(raw: u64) -> ValueId {
        ValueId(raw)
    }

    const fn tag(self) -> u64 {
        self.0 >> TAG_SHIFT
    }

    const fn payload(self) -> u64 {
        self.0 & PAYLOAD
    }

    const fn make(tag: u64, payload: u64) -> ValueId {
        ValueId((tag << TAG_SHIFT) | (payload & PAYLOAD))
    }
}

/// A field name: any value can name a field.
#[derive(Copy, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
#[cfg_attr(feature = "observe", derive(serde::Serialize, serde::Deserialize))]
pub struct Field(pub ValueId);

/// One node of a sequence as a client sees it: `left`, then `elem`, then
/// `right` (`len` elements in all).
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
#[allow(clippy::manual_non_exhaustive)]
pub struct SeqNode {
    pub left: ValueId,
    pub elem: ValueId,
    pub right: ValueId,
    pub len: u64,
    pub(crate) sealed: (),
}

/// An immutable value.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum Value {
    Unit,
    Bool(bool),
    Int(i64),
    Str(Box<str>),
    List(Box<[ValueId]>),
    /// The empty sequence.
    Nil,
    /// A non-empty sequence (see [`Values::seq_concat`]).
    Seq(SeqNode),
}

/// A rope node: `left` then `right`, `len` elements; a unit node holds its
/// one element in `right` with `left` NIL. `pow` is B^len mod P, `hc` the
/// content hash (its elements' polynomial): the id's payload where no other
/// sequence held it first, else a probe's ([`Values::intern_rope`]).
#[derive(Clone, Copy)]
struct Rope {
    len: u64,
    pow: u64,
    hc: u64,
    left: ValueId,
    right: ValueId,
    unit: bool,
}

/// A sequence slot: a node, or a tombstone where a collected node stood
/// that a live node's probe chain passes ([`Values::collect`]): a lookup
/// walks on past it, so a content met again finds its id, never a second.
#[derive(Clone, Copy)]
enum SeqSlot {
    Node(Rope),
    Tomb,
}

/// A shard's lock on a cache line of its own.
#[repr(align(64))]
struct Padded<T>(T);

type Shard<V> = Padded<Lock<FxHashMap<u64, V>>>;

/// What gives a collection its roots ([`Values::collect`]): called once,
/// it hands each root to the function it is given.
pub(crate) type Roots<'a> = dyn FnMut(&mut dyn FnMut(ValueId)) + 'a;

/// Many, each a cache line apart: an intern meets another's lock only when
/// their hashes share a shard ([`shard_of`]).
const SHARDS: usize = 1024;

/// A hash's shard: its bits mixed first (a list's hash is weak in its top
/// bits).
fn shard_of(h: u64) -> usize {
    usize::try_from(h.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 54).unwrap_or(0) & (SHARDS - 1)
}

static INSTANCES: AtomicU64 = AtomicU64::new(1);

/// The payload counter's shards ([`Values::payload_bytes`]): an intern
/// adds to its hash's, not to one count every thread writes.
const BYTE_SHARDS: usize = 64;

/// What a collection freed ([`Values::collect`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Collected {
    pub lists: usize,
    pub ropes: usize,
    pub bytes_before: u64,
    pub bytes_after: u64,
}

/// A plain value's slot: its `Arc` as a raw pointer, null once collected
/// (a list's only), and what is known of it without a look at it, set before
/// the slot is published: whether it holds a list ([`LIST`]) and, of a string,
/// the top of its name ([`Values::name_top`]).
struct Slot {
    ptr: AtomicPtr<Value>,
    what: u32,
}

/// In `Slot::what`: a list.
const LIST: u32 = 1;

/// The top of a name, but for the bit that says [`LIST`] in a slot.
const fn top(name: u64) -> u32 {
    (name >> 32) as u32 & !LIST
}

impl Slot {
    /// `h`: its [`plain_hash`], a string's name.
    fn new(v: Value, h: u64) -> Slot {
        let what = match v {
            Value::List(_) => LIST,
            Value::Str(_) => top(h),
            _ => 0,
        };
        Slot {
            ptr: AtomicPtr::new(Arc::into_raw(Arc::new(v)).cast_mut()),
            what,
        }
    }

    fn is_list(&self) -> bool {
        self.what & LIST != 0
    }
}

impl Drop for Slot {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        let p = *self.ptr.get_mut();
        if !p.is_null() {
            // SAFETY: a non-null slot owns one count of the `Arc` it was
            // made from (`Slot::new`); a collection nulls it as it takes it.
            drop(unsafe { Arc::from_raw(p) });
        }
    }
}

/// The reader pins' shards ([`Values::pins`]).
const PIN_SHARDS: usize = 16;

#[cfg(feature = "observe")]
thread_local! {
    /// This thread makes the collection under way.
    static COLLECTS: Cell<bool> = const { Cell::new(false) };
}

thread_local! {
    /// The store whose evaluation's task this thread runs ([`TaskGuard`]),
    /// 0 for none.
    static TASK_OF: Cell<u64> = const { Cell::new(0) };
    /// This thread's pin shard.
    static PIN_SHARD: usize = {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        NEXT.fetch_add(1, Ordering::Relaxed) % PIN_SHARDS
    };
}

/// A worker's task in an evaluation of the store's engine (a run, its
/// commit, the re-asks it makes: `sched::work`): its reads take no pin.
/// Sound as no collection runs while a task does: `Values::collect` is
/// called by the collector of the evaluation's barrier, which every
/// active worker reaches between its tasks, or by `Engine::collect`,
/// which refuses during an evaluation (`Engine::busy`).
pub(crate) struct TaskGuard(u64);

impl Drop for TaskGuard {
    fn drop(&mut self) {
        TASK_OF.with(|t| t.set(self.0));
    }
}

struct Unpin<'a>(&'a AtomicUsize);

impl Drop for Unpin<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The value store.
pub struct Values {
    /// Interned strings, lists and big integers by payload: no lock to read
    /// (a list's slot emptied by a collection frees its value).
    plain: Table<Slot>,
    /// The readers of a list outside a task of this store's evaluation, by
    /// thread ([`Values::at`]): a collection frees what it took only when
    /// none is pinned.
    pins: Box<[Padded<AtomicUsize>]>,
    /// The lists a collection took while a reader was pinned: freed by the
    /// first collection that finds none pinned.
    graveyard: Lock<Vec<Arc<Value>>>,
    /// The payload bytes made since the store began, less those collected
    /// (plain values and sequence nodes): what a collection is set off by.
    bytes: Box<[Padded<AtomicU64>]>,
    /// Whether `bytes` is kept ([`Values::count_payload`]): only for a
    /// store that collects.
    counting: std::sync::atomic::AtomicBool,
    /// (observe) A collection is under way: whoever makes a value now, but its
    /// own thread ([`COLLECTS`]), was to wait for it (`Engine::beside`).
    #[cfg(feature = "observe")]
    collecting: std::sync::atomic::AtomicBool,
    /// Collections made ([`Values::collections`]).
    collections: AtomicU64,
    /// (observe) The sequence nodes collected: a use of one not made again
    /// since is a root the collection missed.
    #[cfg(feature = "observe")]
    gone_ropes: Lock<FxHashSet<u64>>,
    /// Content hash of a plain value -> its id; a shard's lock is held for
    /// one insert.
    plain_ix: Box<[Shard<ValueId>]>,
    /// Sequence nodes by their id's payload, sharded by it; a lookup holds a
    /// shard's read lock for one map get. Balanced on concat so a sequence
    /// of n elements is O(log n) deep.
    seqs: Box<[Shard<SeqSlot>]>,
    /// Distinct per store, for caches keyed by ids (`instance`).
    instance: u64,
    /// Sequences that met another's content hash and took a probe's id
    /// (a true 61-bit collision).
    probed: AtomicU64,
    /// (test) Every element's hash one: every unit sequence's content hash
    /// meets every other's.
    #[cfg(test)]
    same_hash: std::sync::atomic::AtomicBool,
    /// Its plain values' first payload (`PLAIN_SPAN` times its instance):
    /// the stores of one process give their plain values distinct ids, so
    /// a cache of the process keyed by ids (a font's file, a map's text)
    /// never takes one store's value for another's.
    base: u64,
}

/// The payloads of one store's plain values.
const PLAIN_SPAN: u64 = 1 << 40;

impl Default for Values {
    fn default() -> Self {
        Values::new()
    }
}

/// `a * b mod P` for P = 2^61 - 1 without a division: 2^61 is 1 mod P,
/// so the product's bits past 61 add to its low 61 (the sequence hash's
/// every node takes three: its id, its power, its second hash).
fn mulmod(a: u64, b: u64) -> u64 {
    let x = u128::from(a) * u128::from(b);
    let lo = u64::try_from(x & u128::from(P)).unwrap_or(0);
    let hi = u64::try_from(x >> 61).unwrap_or(0);
    // (hi < 2^61 for a, b < 2^61; the sum's carry folded the same way)
    let s = lo + hi;
    let r = (s & P) + (s >> 61);
    if r >= P { r - P } else { r }
}

fn addmod(a: u64, b: u64) -> u64 {
    let s = a + b;
    if s >= P { s - P } else { s }
}

/// An element's hash, never zero (zero is NIL's payload).
fn elem_hash(x: ValueId) -> u64 {
    let h = hash_words(0x9e37_79b9_7f4a_7c15, &[x.0]) % P;
    if h == 0 { 1 } else { h }
}

/// Probe `k` of content hash `hc`: the payload tried `k`-th (0: the hash
/// itself), never 0 (NIL's).
fn seq_probe(hc: u64, k: u64) -> u64 {
    let p = if k == 0 { hc } else { hash_words(hc, &[k]) % P };
    if p == 0 { seq_probe(hc, k + 1) } else { p }
}

/// Weight-balanced with weights len + 1 and ratio 3.
fn balanced(x: u64, y: u64) -> bool {
    3 * (x + 1) > y && 3 * (y + 1) > x
}

fn plain_hash(v: &Value) -> u64 {
    match v {
        Value::Str(s) => hash_bytes(T_STR, s.as_bytes()),
        Value::List(xs) => {
            let mut h = FxHasher(T_LIST);
            for x in xs {
                h.write_u64(x.0);
            }
            h.finish()
        }
        Value::Int(i) => hash_words(T_BIG, &[i.cast_unsigned()]),
        Value::Unit | Value::Bool(_) | Value::Nil | Value::Seq(_) => 0,
    }
}

impl Values {
    pub fn new() -> Values {
        let instance = INSTANCES.fetch_add(1, Ordering::Relaxed);
        Values {
            plain: Table::new(),
            plain_ix: (0..SHARDS).map(|_| Padded(Lock::new(FxHashMap::default()))).collect(),
            seqs: (0..SHARDS).map(|_| Padded(Lock::new(FxHashMap::default()))).collect(),
            bytes: (0..BYTE_SHARDS).map(|_| Padded(AtomicU64::new(0))).collect(),
            counting: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "observe")]
            collecting: std::sync::atomic::AtomicBool::new(false),
            pins: (0..PIN_SHARDS).map(|_| Padded(AtomicUsize::new(0))).collect(),
            graveyard: Lock::new(Vec::new()),
            collections: AtomicU64::new(0),
            #[cfg(feature = "observe")]
            gone_ropes: Lock::new(FxHashSet::default()),
            instance,
            base: (instance % (PAYLOAD / PLAIN_SPAN)) * PLAIN_SPAN,
            probed: AtomicU64::new(0),
            #[cfg(test)]
            same_hash: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// The index in `plain` of plain value `id`'s payload.
    fn plain_index(&self, id: ValueId) -> usize {
        id.payload()
            .checked_sub(self.base)
            .filter(|&i| i < PLAIN_SPAN)
            .and_then(|i| usize::try_from(i).ok())
            .unwrap_or(usize::MAX)
    }

    /// The id of `v`, made if new.
    pub fn intern(&self, v: Value) -> ValueId {
        match v {
            Value::Unit => ValueId::UNIT,
            Value::Bool(b) => self.bool(b),
            Value::Int(i) => self.int(i),
            Value::Nil => ValueId::NIL,
            Value::Seq(n) => {
                let e = self.seq_unit(n.elem);
                self.seq_concat(n.left, self.seq_concat(e, n.right))
            }
            Value::Str(_) => self.intern_plain(v, T_STR),
            Value::List(_) => self.intern_plain(v, T_LIST),
        }
    }

    fn plain_is(&self, id: ValueId, v: &Value) -> bool {
        self.at(self.plain_index(id), |x| x == Some(v))
    }

    /// The current thread runs a task of this store's evaluation until the
    /// guard drops ([`TaskGuard`]).
    pub(crate) fn task(&self) -> TaskGuard {
        TaskGuard(TASK_OF.with(|t| t.replace(self.instance)))
    }

    /// `f` on the value in slot `i` (None: no such slot, or collected).
    /// A string or big integer is never freed, and no list is freed while
    /// a task of this store runs ([`TaskGuard`]): those read the pointer
    /// as it is. Any other read of a list pins the store first, and a
    /// collection that took the list since keeps it until none is pinned.
    #[inline]
    #[allow(unsafe_code)]
    fn at<R>(&self, i: usize, f: impl FnOnce(Option<&Value>) -> R) -> R {
        let Some(slot) = self.plain.get(i) else { return f(None) };
        if !slot.is_list() || TASK_OF.with(Cell::get) == self.instance {
            // SAFETY: a string's or big integer's slot is never emptied
            // (`Values::collect` empties lists only), and a list's is not
            // emptied while a task of this store runs (`TaskGuard`): the
            // value outlives this borrow.
            return f(unsafe { slot.ptr.load(Ordering::Acquire).as_ref() });
        }
        let pin = &self.pins[PIN_SHARD.with(|s| *s)].0;
        pin.fetch_add(1, Ordering::SeqCst);
        let _unpin = Unpin(pin);
        // SAFETY: pinned before the load (both SeqCst): a collection that
        // empties the slot either finds the pin after its swap and keeps
        // the value (`Values::graveyard`), or swapped before this load,
        // which then reads null.
        f(unsafe { slot.ptr.load(Ordering::SeqCst).as_ref() })
    }

    /// The `Arc` in slot `i`, shared ([`Values::at`]).
    #[allow(unsafe_code)]
    fn arc_at(&self, i: usize) -> Option<Arc<Value>> {
        self.at(i, |x| {
            x.map(|v| {
                let p: *const Value = v;
                // SAFETY: `p` is the slot's `Arc` pointer, alive for this
                // borrow ([`Values::at`]): one more count, then owned.
                unsafe {
                    Arc::increment_strong_count(p);
                    Arc::from_raw(p)
                }
            })
        })
    }

    /// `f` on plain value `id` (None: not this store's). In observe
    /// builds a value collected is a root the collection missed: a panic
    /// naming the id and the caller.
    #[cfg_attr(feature = "observe", track_caller)]
    fn with_plain<R>(&self, id: ValueId, f: impl FnOnce(Option<&Value>) -> R) -> R {
        let i = self.plain_index(id);
        #[cfg(feature = "observe")]
        assert!(
            self.plain
                .get(i)
                .is_none_or(|s| !s.ptr.load(Ordering::Relaxed).is_null()),
            "value {id:?} used after its collection"
        );
        self.at(i, f)
    }

    /// The payload bytes a value holds, as [`Values::payload_bytes`]
    /// counts them.
    fn weight(v: &Value) -> u64 {
        32 + match v {
            Value::Str(s) => s.len() as u64,
            Value::List(xs) => xs.len() as u64 * 8,
            _ => 8,
        }
    }

    /// A sequence node's bytes, as [`Values::payload_bytes`] counts them.
    const ROPE_BYTES: u64 = 72;

    /// Keeps [`Values::payload_bytes`] from now (`on`), counted afresh
    /// from what the store holds, or stops keeping it (then 0): a store
    /// that does not collect pays no count per value made.
    pub(crate) fn count_payload(&self, on: bool) {
        if self.counting.swap(on, Ordering::SeqCst) == on {
            return;
        }
        let (_, plain, seqs) = if on { self.footprint() } else { (0, 0, 0) };
        let total = plain as u64 + seqs as u64 * Self::ROPE_BYTES;
        for (i, b) in self.bytes.iter().enumerate() {
            b.0.store(if i == 0 { total } else { 0 }, Ordering::SeqCst);
        }
    }

    /// The payload bytes the store holds (plain values and sequence nodes),
    /// kept while it collects ([`Values::count_payload`]), else 0.
    pub fn payload_bytes(&self) -> u64 {
        self.bytes.iter().map(|b| b.0.load(Ordering::Relaxed)).sum()
    }

    /// A string, list or big integer by content hash; a hash held by
    /// another value probes on with a salted hash.
    fn intern_plain(&self, v: Value, tag: u64) -> ValueId {
        #[cfg(feature = "observe")]
        assert!(
            !self.collecting.load(Ordering::SeqCst) || COLLECTS.with(Cell::get),
            "a value made while the store is collected: {v:?}"
        );
        let of_v = plain_hash(&v);
        let mut h = of_v;
        loop {
            let shard = &self.plain_ix[shard_of(h)].0;
            let hit = shard.read().get(&h).copied();
            if let Some(id) = hit {
                if self.plain_is(id, &v) {
                    return id;
                }
                h = hash_words(h, &[1]);
                continue;
            }
            let mut w = shard.write();
            if let Some(&id) = w.get(&h) {
                if self.plain_is(id, &v) {
                    return id;
                }
                drop(w);
                h = hash_words(h, &[1]);
                continue;
            }
            if self.counting.load(Ordering::Relaxed) {
                self.bytes[shard_of(h) % BYTE_SHARDS]
                    .0
                    .fetch_add(Self::weight(&v), Ordering::Relaxed);
            }
            let i = self.plain.push_own(self.instance, Slot::new(v, of_v));
            let id = ValueId::make(tag, self.base + i as u64);
            w.insert(h, id);
            return id;
        }
    }

    /// (measure) The plain values' count and payload bytes (a list's ids,
    /// a string's bytes, an allocation's header each), and the sequence
    /// nodes' count: what the store holds now.
    pub fn footprint(&self) -> (usize, usize, usize) {
        let n = self.plain.len();
        let (mut count, mut bytes) = (0usize, 0usize);
        for i in 0..n {
            if let Some(w) = self.at(i, |x| x.map(Self::weight)) {
                count += 1;
                bytes += usize::try_from(w).unwrap_or(0);
            }
        }
        let seqs = self
            .seqs
            .iter()
            .map(|s| s.0.read().values().filter(|x| matches!(x, SeqSlot::Node(_))).count())
            .sum();
        (count, bytes, seqs)
    }

    /// Frees the lists and sequence nodes no root reaches (through a
    /// list's elements, a sequence's nodes and elements): with nothing
    /// running, every id a run or a table holds is among `roots` or
    /// reached from them. Strings and big integers stay (names, a small
    /// share of the payload); a freed list's slot stays, empty, its id
    /// never given again; a sequence node is made again by the same
    /// elements under the same id, a collected node's slot that a live
    /// node's probe chain passes kept as a tombstone ([`SeqSlot::Tomb`]) so
    /// that chain stays whole. The hash index is made anew from what
    /// stays, its probe chains whole.
    #[allow(unsafe_code)]
    pub(crate) fn collect(&self, roots: &mut Roots<'_>) -> Collected {
        #[cfg(feature = "observe")]
        let _said = {
            struct Said<'a>(&'a std::sync::atomic::AtomicBool);
            impl Drop for Said<'_> {
                fn drop(&mut self) {
                    COLLECTS.with(|c| c.set(false));
                    self.0.store(false, Ordering::SeqCst);
                }
            }
            COLLECTS.with(|c| c.set(true));
            self.collecting.store(true, Ordering::SeqCst);
            Said(&self.collecting)
        };
        let counting = self.counting.load(Ordering::SeqCst);
        let before = if counting {
            self.payload_bytes()
        } else {
            let (_, plain, seqs) = self.footprint();
            plain as u64 + seqs as u64 * Self::ROPE_BYTES
        };
        let mut plain_mark = vec![0u64; self.plain.len().div_ceil(64)];
        let mut rope_mark: FxHashSet<u64> = FxHashSet::default();
        // (each root marked as it is given, through a stack of what it
        // reaches: a list of every root at once was 8 bytes a read of
        // every record, its doubling to 512 MiB what the `TikZ` manual's
        // wasm core could not allocate)
        let mut stack: Vec<ValueId> = Vec::new();
        roots(&mut |root| {
            stack.push(root);
            self.mark_from(&mut stack, &mut plain_mark, &mut rope_mark);
        });
        let mut out = Collected {
            bytes_before: before,
            ..Collected::default()
        };
        let mut kept = 0u64;
        let mut taken: Vec<Arc<Value>> = Vec::new();
        // (the hash index made anew as the slots are scanned, not from a
        // list of every value kept: 16 bytes a value at once, 400 MB for
        // the `TikZ` manual's 26 million, which its wasm core's last
        // collection could not allocate)
        for sh in &*self.plain_ix {
            sh.0.write().clear();
        }
        // (every slot there is now: a name the roots' giver was the first to ask
        // for has one past those there were as this began. Left out, it was in no
        // index, and was made again with another id by who asked next; from the
        // next collection on, which found both, it was the first again: the pages'
        // keys of amsldoc's first pages, defined under the second, were not found,
        // the pages dropped, and no edit after changed the PDF)
        for i in 0..self.plain.len() {
            let Some(slot) = self.plain.get(i) else { continue };
            if slot.is_list() && plain_mark.get(i / 64).is_none_or(|m| m & (1 << (i % 64)) == 0) {
                let p = slot.ptr.swap(std::ptr::null_mut(), Ordering::SeqCst);
                if !p.is_null() {
                    // SAFETY: the slot's count of its `Arc`, taken with
                    // the pointer (`Slot`).
                    taken.push(unsafe { Arc::from_raw(p) });
                    out.lists += 1;
                }
                continue;
            }
            let Some((tag, w, h)) = self.at(i, |v| {
                v.map(|v| {
                    let tag = match v {
                        Value::Str(_) => T_STR,
                        Value::List(_) => T_LIST,
                        _ => T_BIG,
                    };
                    (tag, Self::weight(v), plain_hash(v))
                })
            }) else {
                continue;
            };
            kept += w;
            let id = ValueId::make(tag, self.base + i as u64);
            let mut h = h;
            loop {
                let mut w = self.plain_ix[shard_of(h)].0.write();
                if w.contains_key(&h) {
                    drop(w);
                    h = hash_words(h, &[1]);
                    continue;
                }
                w.insert(h, id);
                break;
            }
        }
        // (a reader outside a task pinned before its load: seen here, it
        // may hold what was taken, which waits for a collection that sees
        // none; unseen, its load came after the swaps and read null)
        if self.pins.iter().all(|p| p.0.load(Ordering::SeqCst) == 0) {
            drop(std::mem::take(&mut *self.graveyard.write()));
            drop(taken);
        } else {
            self.graveyard.write().extend(taken);
        }
        // (the slots a live node's probe chain passes, its content hash's
        // probes before its own: kept as tombstones where their nodes go)
        let mut passed: FxHashSet<u64> = FxHashSet::default();
        for sh in &*self.seqs {
            for (&p, x) in sh.0.read().iter() {
                if let SeqSlot::Node(r) = x
                    && p != r.hc
                    && rope_mark.contains(&p)
                {
                    let mut k = 0;
                    while seq_probe(r.hc, k) != p {
                        passed.insert(seq_probe(r.hc, k));
                        k += 1;
                    }
                }
            }
        }
        for sh in &*self.seqs {
            let mut m = sh.0.write();
            let k = m.iter().filter(|(_, x)| matches!(x, SeqSlot::Node(_))).count();
            #[cfg(feature = "observe")]
            {
                let mut gone = self.gone_ropes.write();
                gone.extend(m.keys().filter(|p| !rope_mark.contains(p)).copied());
            }
            m.retain(|p, _| rope_mark.contains(p) || passed.contains(p));
            for (p, x) in m.iter_mut() {
                if !rope_mark.contains(p) {
                    *x = SeqSlot::Tomb;
                }
            }
            m.shrink_to_fit();
            let live = m.iter().filter(|(_, x)| matches!(x, SeqSlot::Node(_))).count();
            out.ropes += k - live;
            kept += live as u64 * Self::ROPE_BYTES;
        }
        for sh in &*self.plain_ix {
            sh.0.write().shrink_to_fit();
        }
        if counting {
            for (i, b) in self.bytes.iter().enumerate() {
                b.0.store(if i == 0 { kept } else { 0 }, Ordering::Relaxed);
            }
        }
        self.collections.fetch_add(1, Ordering::SeqCst);
        out.bytes_after = kept;
        out
    }

    /// Marks what `stack`'s values reach ([`Values::collect`]).
    fn mark_from(&self, stack: &mut Vec<ValueId>, plain_mark: &mut Vec<u64>, rope_mark: &mut FxHashSet<u64>) {
        while let Some(x) = stack.pop() {
            match x.tag() {
                T_SEQ if x != ValueId::NIL => {
                    let p = x.payload();
                    if !rope_mark.insert(p) {
                        continue;
                    }
                    if let Some(SeqSlot::Node(r)) = self.seqs[shard_of(p)].0.read().get(&p).copied() {
                        if !r.unit {
                            stack.push(r.left);
                        }
                        stack.push(r.right);
                    }
                }
                T_STR | T_LIST | T_BIG => {
                    let i = self.plain_index(x);
                    if self.plain.get(i).is_none() {
                        continue;
                    }
                    // (made since the collection began, by who gives the roots)
                    if i / 64 >= plain_mark.len() {
                        plain_mark.resize(i / 64 + 1, 0);
                    }
                    if plain_mark[i / 64] & (1 << (i % 64)) != 0 {
                        continue;
                    }
                    plain_mark[i / 64] |= 1 << (i % 64);
                    if x.tag() == T_LIST {
                        self.at(i, |v| {
                            if let Some(Value::List(xs)) = v {
                                stack.extend(xs.iter().copied());
                            }
                        });
                    }
                }
                _ => {}
            }
        }
    }

    /// The collections made so far.
    pub fn collections(&self) -> u64 {
        self.collections.load(Ordering::SeqCst)
    }

    /// Plain values interned so far.
    pub fn len(&self) -> usize {
        self.plain.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// A hash of `id`'s content, the same in every store (an id is its
    /// store's own: two builds' equal values have other ids): the
    /// identity of a value compared across builds, a page's.
    pub fn digest(&self, id: ValueId) -> u64 {
        match id.tag() {
            T_UNIT | T_BOOL | T_INT => hash_words(0x6469_6765_7374, &[id.0]),
            T_SEQ => {
                let xs = self.seq_to_vec(id);
                let ds: Vec<u64> = xs.iter().map(|&x| self.digest(x)).collect();
                hash_words(T_SEQ, &ds)
            }
            _ => {
                let x = self.plain_full(id);
                match x.as_deref() {
                    Some(Value::Str(s)) => hash_bytes(T_STR, s.as_bytes()),
                    Some(Value::List(xs)) => {
                        let ds: Vec<u64> = xs.iter().map(|&x| self.digest(x)).collect();
                        hash_words(T_LIST, &ds)
                    }
                    Some(Value::Int(i)) => hash_words(T_BIG, &[i.cast_unsigned()]),
                    _ => 0,
                }
            }
        }
    }

    /// A value's name as a number, to be part of another value: its content's
    /// digest, the same in every build. By its id, which a store gives in the
    /// order its runs make values, what holds the name was another value in
    /// the next build: its starts were wrong, and a graph saved by a build on
    /// starts was no other build's.
    pub fn name(&self, id: ValueId) -> u64 {
        self.digest(id)
    }

    /// The top 31 bits of a value's name ([`Values::name`]), at the top of the
    /// number: a string's read off its slot, its text not looked at. (A piece
    /// orders every field it read by their names where a page can end; each name
    /// made of its text again was 0.8% of amsldoc's build.)
    pub fn name_top(&self, id: ValueId) -> u32 {
        if id.tag() == T_STR
            && let Some(slot) = self.plain.get(self.plain_index(id))
        {
            return slot.what & !LIST;
        }
        top(self.name(id))
    }

    /// A number distinct per store, for caches keyed by ids.
    pub fn instance(&self) -> u64 {
        self.instance
    }

    /// The store's instance and the collections it has made: a cache of
    /// ids made at one epoch holds while it lasts (a collected id is never
    /// handed out again, but a cache's id may have been collected).
    pub fn epoch(&self) -> u64 {
        self.instance | (self.collections() << 40)
    }

    pub fn int(&self, i: i64) -> ValueId {
        if (INT_MIN..=INT_MAX).contains(&i) {
            ValueId::make(T_INT, i.cast_unsigned())
        } else {
            self.intern_plain(Value::Int(i), T_BIG)
        }
    }

    pub fn bool(&self, b: bool) -> ValueId {
        ValueId::make(T_BOOL, u64::from(b))
    }

    pub fn str(&self, s: &str) -> ValueId {
        self.intern_plain(Value::Str(s.into()), T_STR)
    }

    pub fn list(&self, xs: Vec<ValueId>) -> ValueId {
        self.intern_plain(Value::List(xs.into_boxed_slice()), T_LIST)
    }

    pub fn list_from(&self, xs: &[ValueId]) -> ValueId {
        self.list(xs.to_vec())
    }

    pub fn field(&self, name: &str) -> Field {
        Field(self.str(name))
    }

    const fn small_int(id: ValueId) -> i64 {
        (id.payload() << 3).cast_signed() >> 3
    }

    /// Plain value `id`, shared (see [`Values::with_plain`]).
    #[cfg_attr(feature = "observe", track_caller)]
    fn plain_full(&self, id: ValueId) -> Option<Arc<Value>> {
        let i = self.plain_index(id);
        self.plain.get(i)?;
        let x = self.arc_at(i);
        #[cfg(feature = "observe")]
        assert!(x.is_some(), "value {id:?} used after its collection");
        x
    }

    /// The value; a sequence node is built on demand.
    #[cfg_attr(feature = "observe", track_caller)]
    pub fn get(&self, id: ValueId) -> Arc<Value> {
        match id.tag() {
            T_UNIT => Arc::new(Value::Unit),
            T_BOOL => Arc::new(Value::Bool(id.payload() != 0)),
            T_INT => Arc::new(Value::Int(Self::small_int(id))),
            T_SEQ => Arc::new(self.seq_value(id)),
            _ => self.plain_full(id).unwrap_or_else(|| Arc::new(Value::Unit)),
        }
    }

    fn seq_value(&self, id: ValueId) -> Value {
        match self.rope(id) {
            None => Value::Nil,
            Some(r) if r.unit => Value::Seq(SeqNode {
                left: ValueId::NIL,
                elem: r.right,
                right: ValueId::NIL,
                len: 1,
                sealed: (),
            }),
            Some(r) => Value::Seq(SeqNode {
                left: r.left,
                elem: self.seq_first(r.right),
                right: self.seq_drop_first(r.right),
                len: r.len,
                sealed: (),
            }),
        }
    }

    /// `f` on the value without an `Arc` clone for inline values.
    #[cfg_attr(feature = "observe", track_caller)]
    pub fn with<R>(&self, id: ValueId, f: impl FnOnce(&Value) -> R) -> R {
        match id.tag() {
            T_UNIT => f(&Value::Unit),
            T_BOOL => f(&Value::Bool(id.payload() != 0)),
            T_INT => f(&Value::Int(Self::small_int(id))),
            T_SEQ => f(&self.seq_value(id)),
            _ => self.with_plain(id, |x| f(x.unwrap_or(&Value::Unit))),
        }
    }

    /// (a small integer answered inline, a big one out of line: the
    /// slot's load kept out of every caller's frame)
    #[inline]
    #[cfg_attr(feature = "observe", track_caller)]
    pub fn as_int(&self, id: ValueId) -> Option<i64> {
        match id.tag() {
            T_INT => Some(Self::small_int(id)),
            T_BIG => self.big_int(id),
            _ => None,
        }
    }

    #[inline(never)]
    #[cfg_attr(feature = "observe", track_caller)]
    fn big_int(&self, id: ValueId) -> Option<i64> {
        self.with_plain(id, |x| match x {
            Some(Value::Int(i)) => Some(*i),
            _ => None,
        })
    }

    #[cfg_attr(feature = "observe", track_caller)]
    pub fn as_str(&self, id: ValueId) -> Option<String> {
        self.with_str(id, str::to_owned)
    }

    #[cfg_attr(feature = "observe", track_caller)]
    pub fn with_str<R>(&self, id: ValueId, f: impl FnOnce(&str) -> R) -> Option<R> {
        if id.tag() != T_STR {
            return None;
        }
        self.with_plain(id, |x| match x {
            Some(Value::Str(s)) => Some(f(s)),
            _ => None,
        })
    }

    #[cfg_attr(feature = "observe", track_caller)]
    pub fn with_list<R>(&self, id: ValueId, f: impl FnOnce(&[ValueId]) -> R) -> Option<R> {
        if id.tag() != T_LIST {
            return None;
        }
        self.with_plain(id, |x| match x {
            Some(Value::List(xs)) => Some(f(xs)),
            _ => None,
        })
    }

    pub fn as_bool(&self, id: ValueId) -> Option<bool> {
        (id.tag() == T_BOOL).then(|| id.payload() != 0)
    }

    #[cfg_attr(feature = "observe", track_caller)]
    fn rope(&self, id: ValueId) -> Option<Rope> {
        if id.tag() != T_SEQ || id == ValueId::NIL {
            return None;
        }
        let p = id.payload();
        let r = match self.seqs[shard_of(p)].0.read().get(&p) {
            Some(SeqSlot::Node(r)) => Some(*r),
            _ => None,
        };
        #[cfg(feature = "observe")]
        assert!(
            r.is_some() || !self.gone_ropes.read().contains(&p),
            "sequence {id:?} used after its collection"
        );
        r
    }

    /// The id of the sequence node `r`: its content hash's slot, or the
    /// first probe's past slots that hold other sequences (and tombstones,
    /// [`SeqSlot::Tomb`]); a node there of the same elements (the same
    /// children, else verified element by element, [`Values::seq_eq`]) is
    /// the sequence's id already, whatever its shape.
    fn intern_rope(&self, r: Rope) -> ValueId {
        let mut k = 0;
        loop {
            let p = seq_probe(r.hc, k);
            let shard = &self.seqs[shard_of(p)].0;
            let hit = shard.read().get(&p).copied();
            let hit = match hit {
                Some(x) => Some(x),
                None => {
                    // (an empty slot: the content is not in the store; it is
                    // made here, unless another thread made a node here
                    // since, which is looked at as a hit)
                    match shard.write().entry(p) {
                        std::collections::hash_map::Entry::Vacant(e) => {
                            e.insert(SeqSlot::Node(r));
                            if self.counting.load(Ordering::Relaxed) {
                                self.bytes[shard_of(p) % BYTE_SHARDS]
                                    .0
                                    .fetch_add(Self::ROPE_BYTES, Ordering::Relaxed);
                            }
                            if k > 0 {
                                self.probed.fetch_add(1, Ordering::Relaxed);
                            }
                            return ValueId::make(T_SEQ, p);
                        }
                        std::collections::hash_map::Entry::Occupied(e) => Some(*e.get()),
                    }
                }
            };
            if let Some(SeqSlot::Node(o)) = hit
                && self.same_rope(p, &o, &r)
            {
                return ValueId::make(T_SEQ, p);
            }
            k += 1;
        }
    }

    /// Whether node `o` (at payload `p`) has the elements of `r`: the same
    /// content hash and length first, then the same children (or element),
    /// else element by element.
    fn same_rope(&self, p: u64, o: &Rope, r: &Rope) -> bool {
        if o.hc != r.hc || o.len != r.len || o.unit != r.unit {
            return false;
        }
        if o.unit {
            return o.right == r.right;
        }
        if o.left == r.left && o.right == r.right {
            return true;
        }
        self.seq_eq(&[ValueId::make(T_SEQ, p)], &[r.left, r.right])
    }

    /// Whether the elements of the sequences `a` (in order) are those of
    /// `b`: ids equal are equal sequences (every id is verified when made),
    /// so a subtree both share is skipped whole; a node unlike the other
    /// side's is opened, the longer first.
    fn seq_eq(&self, a: &[ValueId], b: &[ValueId]) -> bool {
        let mut x: Vec<ValueId> = a.iter().rev().copied().collect();
        let mut y: Vec<ValueId> = b.iter().rev().copied().collect();
        loop {
            let (p, q) = match (x.last().copied(), y.last().copied()) {
                (None, None) => return true,
                (Some(p), Some(q)) => (p, q),
                _ => return false,
            };
            if p == q {
                x.pop();
                y.pop();
                continue;
            }
            let (pr, qr) = (self.rope_of(p), self.rope_of(q));
            if pr.unit && qr.unit {
                if pr.right != qr.right {
                    return false;
                }
                x.pop();
                y.pop();
            } else if !pr.unit && (qr.unit || pr.len >= qr.len) {
                x.pop();
                x.push(pr.right);
                x.push(pr.left);
            } else {
                y.pop();
                y.push(qr.right);
                y.push(qr.left);
            }
        }
    }

    /// The sequences made under a probe's id since the store began: two
    /// contents met in one content hash (61 bits) and each kept its own id.
    pub fn seq_probed(&self) -> u64 {
        self.probed.load(Ordering::Relaxed)
    }

    /// (test) Every element's hash one from now: unit sequences of
    /// different elements meet in one content hash, and so do sequences of
    /// their permutations.
    #[cfg(test)]
    pub(crate) fn force_one_elem_hash(&self) {
        self.same_hash.store(true, Ordering::Relaxed);
    }

    /// An element's hash in this store (see [`Values::force_one_elem_hash`]),
    /// of its id as the store places it ([`Values::stable_raw`]): a
    /// sequence's id is the same in every store that holds its elements at
    /// the same places (a graph imported, `crate::persist`).
    fn elem_hash_of(&self, x: ValueId) -> u64 {
        #[cfg(test)]
        if self.same_hash.load(Ordering::Relaxed) {
            return 1;
        }
        elem_hash(ValueId(self.stable_raw(x)))
    }

    /// The id's 64 bits with the store's own base taken off a plain
    /// value's (a string, list or big integer: its place in the store):
    /// what a value's id is in every store that holds it at the same
    /// place. A graph imported (`crate::persist`) puts every value it holds
    /// where the exporting store had it, so a hash of ids a run made in
    /// one (a page's key, a box head's hash) is the hash the same run
    /// makes in the other; [`ValueId::raw`] differs between stores of one
    /// process by their bases.
    #[must_use]
    pub fn stable_raw(&self, id: ValueId) -> u64 {
        match id.tag() {
            T_STR | T_LIST | T_BIG => match id.payload().checked_sub(self.base) {
                Some(i) if i < PLAIN_SPAN => ValueId::make(id.tag(), i).0,
                _ => id.0,
            },
            _ => id.0,
        }
    }

    /// The id in this store of the value another store named by
    /// `stable` ([`Values::stable_raw`] there): the value is at the same
    /// place here (a graph imported).
    #[must_use]
    pub fn from_stable(&self, stable: u64) -> ValueId {
        let id = ValueId(stable);
        match id.tag() {
            T_STR | T_LIST | T_BIG if id.payload() < PLAIN_SPAN => ValueId::make(id.tag(), self.base + id.payload()),
            _ => id,
        }
    }

    /// A plain value's place in this store (its payload less the base),
    /// None for another kind or another store's.
    pub(crate) fn plain_place(&self, id: ValueId) -> Option<u64> {
        matches!(id.tag(), T_STR | T_LIST | T_BIG)
            .then(|| id.payload().checked_sub(self.base))
            .flatten()
            .filter(|&i| i < PLAIN_SPAN)
    }

    /// (import, `crate::persist`) Plain value `v` (a string, list or big
    /// integer) put at place `at`, where the exporting store had it: its
    /// id there. The place already holding `v` (made before the import
    /// as the exporting store made it) is that value's; one holding
    /// another value, or `v` held at another place, is an error.
    pub(crate) fn place_plain(&self, at: u64, v: Value) -> Result<ValueId, String> {
        let tag = match &v {
            Value::Str(_) => T_STR,
            Value::List(_) => T_LIST,
            Value::Int(_) => T_BIG,
            _ => return Err("a placed value not plain".to_owned()),
        };
        if at >= PLAIN_SPAN {
            return Err("a value's place out of range".to_owned());
        }
        let id = ValueId::make(tag, self.base + at);
        let i = usize::try_from(at).map_err(|_| "a value's place out of range".to_owned())?;
        if self.plain.get(i).is_some() {
            return if self.plain_is(id, &v) {
                Ok(id)
            } else {
                Err(format!("value place {at} holds another value"))
            };
        }
        let of_v = plain_hash(&v);
        let mut h = of_v;
        loop {
            let shard = &self.plain_ix[shard_of(h)].0;
            let mut w = shard.write();
            match w.get(&h) {
                Some(&o) if self.plain_is(o, &v) => {
                    return Err(format!("a value of place {at} held at another"));
                }
                Some(_) => {
                    drop(w);
                    h = hash_words(h, &[1]);
                }
                None => {
                    if self.counting.load(Ordering::Relaxed) {
                        self.bytes[shard_of(h) % BYTE_SHARDS]
                            .0
                            .fetch_add(Self::weight(&v), Ordering::Relaxed);
                    }
                    self.plain.place(i, Slot::new(v, of_v));
                    w.insert(h, id);
                    return Ok(id);
                }
            }
        }
    }

    /// (import) The sequence node `l` then `r` as the exporting store
    /// shaped it (no rebalancing), both non-empty sequences of this
    /// store: its id, which is its content's.
    pub(crate) fn seq_node_exact(&self, l: ValueId, r: ValueId) -> Option<ValueId> {
        let (lr, rr) = (self.rope(l)?, self.rope(r)?);
        Some(self.node(l, &lr, r, &rr))
    }

    /// The one-element sequence.
    pub fn seq_unit(&self, x: ValueId) -> ValueId {
        self.intern_rope(Rope {
            len: 1,
            pow: B,
            hc: self.elem_hash_of(x),
            left: ValueId::NIL,
            right: x,
            unit: true,
        })
    }

    /// A sequence: a non-sequence is the unit sequence of itself.
    fn as_seq(&self, x: ValueId) -> ValueId {
        if x.tag() == T_SEQ { x } else { self.seq_unit(x) }
    }

    /// `a` then `b`; the id is the elements' (one per content, whatever the
    /// shape).
    pub fn seq_concat(&self, a: ValueId, b: ValueId) -> ValueId {
        let (a, b) = (self.as_seq(a), self.as_seq(b));
        if a == ValueId::NIL {
            return b;
        }
        if b == ValueId::NIL {
            return a;
        }
        self.join(a, b)
    }

    /// A rope not in this store (another store's id): a unit of itself.
    fn rope_of(&self, s: ValueId) -> Rope {
        self.rope(s).unwrap_or(Rope {
            len: 1,
            pow: B,
            hc: self.elem_hash_of(s),
            left: ValueId::NIL,
            right: s,
            unit: true,
        })
    }

    /// The node `l` then `r`.
    fn node(&self, l: ValueId, lr: &Rope, r: ValueId, rr: &Rope) -> ValueId {
        self.intern_rope(Rope {
            len: lr.len + rr.len,
            pow: mulmod(lr.pow, rr.pow),
            hc: addmod(mulmod(lr.hc, rr.pow), rr.hc),
            left: l,
            right: r,
            unit: false,
        })
    }

    fn node2(&self, l: ValueId, r: ValueId) -> ValueId {
        self.node(l, &self.rope_of(l), r, &self.rope_of(r))
    }

    /// The weight-balanced join of two non-empty sequences.
    fn join(&self, l: ValueId, r: ValueId) -> ValueId {
        let (lr, rr) = (self.rope_of(l), self.rope_of(r));
        if balanced(lr.len, rr.len) || lr.unit && rr.unit {
            return self.node(l, &lr, r, &rr);
        }
        if lr.len > rr.len && !lr.unit {
            let (a, b) = (lr.left, lr.right);
            let t = self.join(b, r);
            let (ar, tr) = (self.rope_of(a), self.rope_of(t));
            if balanced(ar.len, tr.len) || tr.unit {
                return self.node(a, &ar, t, &tr);
            }
            let (t1, t2) = (tr.left, tr.right);
            let (t1r, t2r) = (self.rope_of(t1), self.rope_of(t2));
            if t1r.unit || balanced(ar.len, t1r.len) && balanced(ar.len + t1r.len, t2r.len) {
                let n = self.node(a, &ar, t1, &t1r);
                return self.node2(n, t2);
            }
            let (t11, t12) = (t1r.left, t1r.right);
            let (x, y) = (self.node2(a, t11), self.node2(t12, t2));
            self.node2(x, y)
        } else if !rr.unit {
            let (c, d) = (rr.left, rr.right);
            let t = self.join(l, c);
            let (tr, dr) = (self.rope_of(t), self.rope_of(d));
            if balanced(tr.len, dr.len) || tr.unit {
                return self.node(t, &tr, d, &dr);
            }
            let (t1, t2) = (tr.left, tr.right);
            let (t1r, t2r) = (self.rope_of(t1), self.rope_of(t2));
            if t2r.unit || balanced(t2r.len, dr.len) && balanced(t1r.len, t2r.len + dr.len) {
                let n = self.node(t2, &t2r, d, &dr);
                return self.node2(t1, n);
            }
            let (t21, t22) = (t2r.left, t2r.right);
            let (x, y) = (self.node2(t1, t21), self.node2(t22, d));
            self.node2(x, y)
        } else {
            self.node(l, &lr, r, &rr)
        }
    }

    fn seq_first(&self, s: ValueId) -> ValueId {
        let mut s = s;
        loop {
            let r = self.rope_of(s);
            if r.unit {
                return r.right;
            }
            s = r.left;
        }
    }

    fn seq_drop_first(&self, s: ValueId) -> ValueId {
        let r = self.rope_of(s);
        if r.unit {
            return ValueId::NIL;
        }
        let l = self.seq_drop_first(r.left);
        self.seq_concat(l, r.right)
    }

    pub fn seq_to_vec(&self, s: ValueId) -> Vec<ValueId> {
        let mut out = Vec::with_capacity(usize::try_from(self.seq_len(s)).unwrap_or(0));
        let mut stack = vec![s];
        while let Some(x) = stack.pop() {
            match self.rope(x) {
                None => {
                    if x.tag() != T_SEQ {
                        out.push(x);
                    }
                }
                Some(r) if r.unit => out.push(r.right),
                Some(r) => {
                    stack.push(r.right);
                    stack.push(r.left);
                }
            }
        }
        out
    }

    /// `Ok(x)` for a unit sequence, `Err((left, right))` for a longer one,
    /// None for NIL or a non-sequence.
    pub fn seq_split(&self, s: ValueId) -> Option<Result<ValueId, (ValueId, ValueId)>> {
        let r = self.rope(s)?;
        Some(if r.unit { Ok(r.right) } else { Err((r.left, r.right)) })
    }

    /// Element `i`, in the rope's depth.
    pub fn seq_nth(&self, s: ValueId, i: u64) -> Option<ValueId> {
        let (mut s, mut i) = (s, i);
        loop {
            let r = self.rope(s)?;
            if r.unit {
                return (i == 0).then_some(r.right);
            }
            let ll = self.rope(r.left).map_or(0, |x| x.len);
            if i < ll {
                s = r.left;
            } else {
                i -= ll;
                s = r.right;
            }
        }
    }

    pub fn seq_len(&self, s: ValueId) -> u64 {
        self.rope(s).map_or(0, |r| r.len)
    }

    /// For diagnostics.
    pub fn render(&self, id: ValueId) -> String {
        match id.tag() {
            T_UNIT => "()".to_owned(),
            T_BOOL => format!("{}", id.payload() != 0),
            T_INT => format!("{}", Self::small_int(id)),
            T_SEQ => {
                let xs = self.seq_to_vec(id);
                let shown: Vec<String> = xs.iter().take(8).map(|&x| self.render(x)).collect();
                let more = if xs.len() > 8 { ", .." } else { "" };
                format!("<{}{more}>", shown.join(", "))
            }
            _ => {
                let x = self.arc_at(self.plain_index(id));
                match x.as_deref() {
                    Some(Value::Str(s)) => format!("{s:?}"),
                    Some(Value::Int(i)) => format!("{i}"),
                    Some(Value::List(xs)) => {
                        let shown: Vec<String> = xs.iter().take(16).map(|&x| self.render(x)).collect();
                        let more = if xs.len() > 16 { ", .." } else { "" };
                        format!("[{}{more}]", shown.join(", "))
                    }
                    _ => format!("#{}", id.0),
                }
            }
        }
    }
}

/// A fast non-cryptographic hasher (FxHash).
#[derive(Default, Clone, Copy)]
pub struct FxHasher(u64);

const SEED: u64 = 0x51_7c_c1_b7_27_22_0a_95;

impl Hasher for FxHasher {
    /// A word at a time: the bytes in little-endian 8-byte words, the
    /// last one padded with zeros.
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let (words, r) = bytes.as_chunks::<8>();
        for w in words {
            self.write_u64(u64::from_le_bytes(*w));
        }
        if !r.is_empty() {
            let mut b = [0u8; 8];
            b[..r.len()].copy_from_slice(r);
            self.write_u64(u64::from_le_bytes(b));
        }
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(SEED);
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.write_u64(u64::from(i));
    }

    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.write_u64(u64::from(i));
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.write_u64(u64::from(i));
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.write_u64(i as u64);
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

pub type FxHashMap<K, V> = std::collections::HashMap<K, V, BuildHasherDefault<FxHasher>>;
pub type FxHashSet<K> = std::collections::HashSet<K, BuildHasherDefault<FxHasher>>;

/// The 128-bit product of `a` and `b`, its halves folded (wyhash's
/// `mum`): every bit of each factor reaches every bit of the result.
#[inline]
fn mum(a: u64, b: u64) -> u64 {
    let r = u128::from(a) * u128::from(b);
    (r as u64) ^ ((r >> 64) as u64)
}

const FP0: u64 = 0xa076_1d64_78bd_642f;
const FP1: u64 = 0xe703_7ed1_a0b4_28db;
const FP2: u64 = 0x8ebc_6af0_9c88_c6e3;

/// One word into a fingerprint's state: the word and the state are
/// multiplied out whole, so a difference in any bit of either moves the
/// state everywhere (no two inputs collide by construction, as
/// [`FxHasher`]'s rotate-xor-multiply does when one word's high byte and
/// the next word's low bits differ: `cs:fp_set:Nn` and `cs:fp_sub:Nn`).
#[inline]
fn fp_step(h: u64, w: u64) -> u64 {
    mum(h ^ w ^ FP0, h.rotate_left(32) ^ FP1)
}

/// A fingerprint's last step (murmur3's `fmix64`).
#[inline]
fn fp_finish(mut h: u64) -> u64 {
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h = h.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    h ^ (h >> 33)
}

/// A fingerprint of words, seeded: what this crate and its clients key
/// values, caches and identities by where they do not compare the whole
/// key (the value store's digests, a page's identity). Not [`FxHasher`],
/// whose structure makes colliding inputs easy to meet; two inputs
/// collide here only as two random 64-bit numbers do.
#[inline]
pub fn hash_words(seed: u64, words: &[u64]) -> u64 {
    let mut h = seed ^ FP2;
    for &w in words {
        h = fp_step(h, w);
    }
    fp_finish(h ^ (words.len() as u64))
}

/// A fingerprint of bytes, seeded ([`hash_words`]): the bytes in
/// little-endian 8-byte words, the last one padded with zeros, and the
/// length, so that a text and the same text with NULs after it differ.
#[inline]
pub fn hash_bytes(seed: u64, b: &[u8]) -> u64 {
    let mut h = HashBytes::new(seed);
    h.end(b)
}

/// [`hash_bytes`] taken a piece at a time (a save made in slices, between
/// which its host runs): [`HashBytes::more`] with whole words (a length a
/// multiple of 8), then [`HashBytes::end`] with the rest. The same
/// fingerprint as [`hash_bytes`] of the pieces joined.
#[derive(Debug, Clone, Copy)]
pub struct HashBytes {
    h: u64,
    len: u64,
}

impl HashBytes {
    #[must_use]
    pub fn new(seed: u64) -> HashBytes {
        HashBytes { h: seed ^ FP2, len: 0 }
    }

    /// `b`'s words taken. `b`'s length is a multiple of 8.
    ///
    /// # Panics
    ///
    /// Where it is not.
    #[inline]
    pub fn more(&mut self, b: &[u8]) {
        let (words, r) = b.as_chunks::<8>();
        assert!(r.is_empty(), "whole words before the end");
        for w in words {
            self.h = fp_step(self.h, u64::from_le_bytes(*w));
        }
        self.len += b.len() as u64;
    }

    /// The fingerprint, `b` the last of the bytes (any length).
    #[must_use]
    #[inline]
    pub fn end(&mut self, b: &[u8]) -> u64 {
        let (words, r) = b.as_chunks::<8>();
        for w in words {
            self.h = fp_step(self.h, u64::from_le_bytes(*w));
        }
        if !r.is_empty() {
            let mut x = [0u8; 8];
            x[..r.len()].copy_from_slice(r);
            self.h = fp_step(self.h, u64::from_le_bytes(x));
        }
        fp_finish(self.h ^ (self.len + b.len() as u64))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::{Ctx, Engine, Operation, Stop, ValueId};

    /// `[a, b]`: the sequence of a then b (every element's hash one where
    /// the store was told so).
    struct Units;

    impl Operation for Units {
        fn name(&self) -> &'static str {
            "units"
        }

        fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
            let v = cx.values();
            let (a, b) = (v.seq_unit(cx.args()[0]), v.seq_unit(cx.args()[1]));
            Ok(v.seq_concat(a, b))
        }
    }

    /// The division-free product is the remainder's, over the inputs'
    /// edges and a spread of others.
    /// The top of a name read off a value's slot is its name's: of a string made
    /// or put in its place, and of what is no string.
    #[test]
    fn the_top_of_a_name_is_its_names() {
        let v = super::Values::new();
        let mut xs: Vec<_> = (0..500).map(|i| v.str(&format!("f{i}"))).collect();
        xs.extend([v.int(3), v.int(i64::MAX), v.list(vec![xs[0], xs[1]]), v.str("")]);
        for x in xs {
            assert_eq!(u64::from(v.name_top(x)), v.name(x) >> 33 << 1);
        }
    }

    #[test]
    fn mulmod_is_the_remainder() {
        let p = u128::from(super::P);
        let mut xs = vec![
            0,
            1,
            2,
            super::P - 1,
            super::P,
            super::P - 2,
            1 << 60,
            (1 << 61) - 1,
            super::B,
        ];
        let mut h = 0x9e37_79b9_7f4a_7c15_u64;
        for _ in 0..2000 {
            h = h
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            xs.push(h >> 3);
        }
        for &a in &xs {
            for &b in xs.iter().take(64) {
                let want = u64::try_from((u128::from(a) * u128::from(b)) % p).unwrap();
                assert_eq!(super::mulmod(a, b), want, "{a} * {b}");
            }
        }
    }

    /// The same elements through different concatenations (left-deep,
    /// right-deep, halves, thirds, units and NIL in between, a nested
    /// sequence as an element) are one id; the content hash composes as the
    /// elements' polynomial; nothing probed.
    #[test]
    fn one_content_in_any_concat_shape_is_one_id() {
        let v = super::Values::new();
        let xs: Vec<ValueId> = (0..200).map(|i| v.int(i * 7 - 300)).collect();
        let inner = xs[..5].iter().fold(ValueId::NIL, |s, &x| v.seq_concat(s, x));
        let mut xs = xs;
        xs.push(inner);
        let shapes = shapes(&v, &xs);
        for &s in &shapes[1..] {
            assert_eq!(s, shapes[0]);
        }
        assert_eq!(v.seq_to_vec(shapes[0]), xs);
        let hc = v.rope(shapes[0]).map(|r| (r.len, r.hc));
        let want = xs.iter().fold(0, |h, &x| {
            super::addmod(
                super::mulmod(h, super::B),
                super::elem_hash(ValueId::from_raw(v.stable_raw(x))),
            )
        });
        assert_eq!(hc, Some((201, want)));
        assert_eq!(v.seq_probed(), 0);
    }

    /// The same elements made in four shapes: left-deep, right-deep, by
    /// halves (NIL between), by thirds.
    fn shapes(v: &super::Values, xs: &[ValueId]) -> Vec<ValueId> {
        fn halves(v: &super::Values, xs: &[ValueId]) -> ValueId {
            match xs.len() {
                0 => ValueId::NIL,
                1 => v.seq_concat(ValueId::NIL, v.seq_unit(xs[0])),
                n => {
                    let (a, b) = (halves(v, &xs[..n / 2]), halves(v, &xs[n / 2..]));
                    v.seq_concat(v.seq_concat(a, ValueId::NIL), b)
                }
            }
        }
        let left = xs.iter().fold(ValueId::NIL, |s, &x| v.seq_concat(s, v.seq_unit(x)));
        let right = xs
            .iter()
            .rev()
            .fold(ValueId::NIL, |s, &x| v.seq_concat(v.seq_unit(x), s));
        let t = xs.len() / 3;
        let thirds = {
            let (a, b, c) = (halves(v, &xs[..t]), halves(v, &xs[t..t + 1]), halves(v, &xs[t + 1..]));
            v.seq_concat(a, v.seq_concat(b, c))
        };
        vec![left, right, halves(v, xs), thirds]
    }

    /// Every element's hash forced to one: unit sequences of different
    /// elements, and a sequence and its permutations, meet in one content
    /// hash. Each content keeps an id of its own (probed past the first),
    /// its elements the right ones; the same content in other shapes is
    /// still one id (verified element by element); an evaluation at -j1
    /// and -j4 makes them and ends well.
    #[test]
    fn contents_that_meet_in_one_hash_keep_their_own_ids() {
        let v = super::Values::new();
        v.force_one_elem_hash();
        let xs: Vec<ValueId> = (1..=6).map(|i| v.int(i)).collect();
        let units: Vec<ValueId> = xs.iter().map(|&x| v.seq_unit(x)).collect();
        for (i, &u) in units.iter().enumerate() {
            assert_eq!(v.seq_to_vec(u), vec![xs[i]]);
            for &w in &units[..i] {
                assert_ne!(u, w);
            }
            assert_eq!(v.seq_unit(xs[i]), u, "made again: the same id");
        }
        let ab = v.seq_concat(units[0], units[1]);
        let ba = v.seq_concat(units[1], units[0]);
        assert_ne!(ab, ba);
        assert_eq!(v.seq_to_vec(ab), vec![xs[0], xs[1]]);
        assert_eq!(v.seq_to_vec(ba), vec![xs[1], xs[0]]);
        assert_eq!(v.rope(ab).map(|r| r.hc), v.rope(ba).map(|r| r.hc), "one content hash");
        // (permutations of 40 elements over 6 values, each in four shapes)
        let mut seen: Vec<(Vec<ValueId>, ValueId)> = Vec::new();
        for k in 0..8u64 {
            let ys: Vec<ValueId> = (0..40u64)
                .map(|i| xs[usize::try_from((i * (k + 1) + k * k) % 6).unwrap()])
                .collect();
            let sh = shapes(&v, &ys);
            for &s in &sh[1..] {
                assert_eq!(s, sh[0], "permutation {k}: one id whatever the shape");
            }
            assert_eq!(v.seq_to_vec(sh[0]), ys);
            for (zs, id) in &seen {
                assert_eq!(*zs == ys, *id == sh[0], "permutation {k}: ids equal as contents are");
            }
            seen.push((ys, sh[0]));
        }
        assert!(v.seq_probed() > 0);
        for j in [1, 4] {
            let e = Engine::new();
            let v = e.values();
            v.force_one_elem_hash();
            let units = e.register(Arc::new(Units));
            let u = e.new_unit();
            e.push(u, units, vec![v.int(1), v.int(2)]);
            e.push(u, units, vec![v.int(2), v.int(1)]);
            assert!(e.evaluate(j).is_ok(), "-j{j}");
            let (a, b) = (v.seq_unit(v.int(1)), v.seq_unit(v.int(2)));
            assert_ne!(a, b);
            assert_eq!(v.seq_to_vec(v.seq_concat(a, b)), vec![v.int(1), v.int(2)]);
        }
    }

    /// What the roots' giver makes as it gives them, the first to ask for a name,
    /// is one value after as before: found by its content, with what it holds.
    #[test]
    fn a_value_made_while_the_roots_are_given_keeps_its_id() {
        let v = super::Values::new();
        let old = v.list(vec![v.str("held by one made now")]);
        let mut made = Vec::new();
        // (more than a thread's run of slots, so that some are past those there
        // were as the collection began)
        v.collect(&mut |keep: &mut dyn FnMut(ValueId)| {
            for i in 0..200 {
                made.push(v.str(&format!("asked for first by a collection {i}")));
            }
            let l = v.list(vec![old, made[0]]);
            made.push(l);
            keep(l);
        });
        let l = made.pop().unwrap();
        for (i, &x) in made.iter().enumerate() {
            assert_eq!(v.str(&format!("asked for first by a collection {i}")), x);
        }
        assert_eq!(v.with_list(l, <[ValueId]>::to_vec), Some(vec![old, made[0]]));
        assert!(v.with_list(old, |xs| xs.len()).is_some(), "held by it, and taken");
        assert_eq!(v.list(vec![old, made[0]]), l);
    }

    /// A content whose id is a probe's, its content hash's slot held by
    /// another that is collected: the slot stays a tombstone, and the
    /// content made again walks past it to its id, one id still; the
    /// collected content made again takes a new one, not the tombstone.
    #[test]
    fn a_collected_slot_a_probe_passed_keeps_one_id() {
        let v = super::Values::new();
        v.force_one_elem_hash();
        let (x1, x2) = (v.int(1), v.int(2));
        let a = v.seq_unit(x1);
        let b = v.seq_unit(x2);
        assert_ne!(a, b);
        assert_eq!(a.payload(), 1, "the content hash's slot");
        let c = v.collect(&mut |k: &mut dyn FnMut(ValueId)| k(b));
        assert_eq!(c.ropes, 1, "a collected");
        assert!(v.rope(a).is_none());
        assert_eq!(v.seq_unit(x2), b, "made again across the tombstone: its id");
        assert_eq!(v.seq_to_vec(b), vec![x2]);
        let a2 = v.seq_unit(x1);
        assert_ne!(a2, a, "the tombstone is not taken");
        assert_ne!(a2, b);
        assert_eq!(v.seq_to_vec(a2), vec![x1]);
        // (b collected too: a2's chain passes both slots, both tombstones,
        // and a2 made again is a2)
        let c = v.collect(&mut |k: &mut dyn FnMut(ValueId)| k(a2));
        assert_eq!(c.ropes, 1, "b collected");
        assert_eq!(v.footprint().2, 1);
        assert_eq!(v.seq_unit(x1), a2);
    }
}
