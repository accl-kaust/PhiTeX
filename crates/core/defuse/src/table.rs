//! An append-only table: fixed chunks of slots, each set once. Reads take no
//! lock and never wait on an append; an index is stable for ever. Nodes,
//! segments, operations and plain values live in tables, so an id is looked
//! up without touching any lock.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

const CHUNK_BITS: u32 = 16;
const CHUNK: usize = 1 << CHUNK_BITS;
const CHUNKS: usize = 1 << 14;

/// The indices a thread takes at once ([`Table::push_own`]).
const BLOCK: usize = 64;

/// A chunk: `CHUNK` slots, each set once.
type Chunk<T> = Box<[OnceLock<T>]>;

pub(crate) struct Table<T> {
    /// A chunk is made on first use; a slot is set once.
    chunks: Box<[OnceLock<Chunk<T>>]>,
    next: AtomicUsize,
}

impl<T> Table<T> {
    pub(crate) fn new() -> Table<T> {
        Table {
            chunks: (0..CHUNKS).map(|_| OnceLock::new()).collect(),
            next: AtomicUsize::new(0),
        }
    }

    /// The next index, its slot still empty: an id can be made before its
    /// entry is built. `set` fills it, exactly once, into a chunk made
    /// here: a slot set under a lock (a placement under its segment's)
    /// allocates nothing.
    pub(crate) fn reserve(&self) -> usize {
        let i = self.next.fetch_add(1, Ordering::AcqRel);
        assert!(i < CHUNK * CHUNKS, "table full");
        self.chunk(i);
        i
    }

    /// `n` next indices in a row, the first returned.
    pub(crate) fn reserve_n(&self, n: usize) -> usize {
        let i = self.next.fetch_add(n, Ordering::AcqRel);
        assert!(i + n <= CHUNK * CHUNKS, "table full");
        for c in (i >> CHUNK_BITS)..=((i + n.max(1) - 1) >> CHUNK_BITS) {
            self.chunk(c << CHUNK_BITS);
        }
        i
    }

    fn chunk(&self, i: usize) -> &Chunk<T> {
        self.chunks[i >> CHUNK_BITS].get_or_init(|| (0..CHUNK).map(|_| OnceLock::new()).collect())
    }

    pub(crate) fn set(&self, i: usize, x: T) {
        assert!(
            self.chunk(i)[i & (CHUNK - 1)].set(x).is_ok(),
            "table slot {i} set twice"
        );
    }

    /// (import) `x` set at index `i`, whatever was handed out: the
    /// indices before it not set stay empty, the next handed out after it.
    pub(crate) fn place(&self, i: usize, x: T) {
        assert!(i < CHUNK * CHUNKS, "table full");
        self.set(i, x);
        self.next.fetch_max(i + 1, Ordering::AcqRel);
    }

    pub(crate) fn push(&self, x: T) -> usize {
        let i = self.reserve();
        self.set(i, x);
        i
    }

    /// [`Table::push`] into this thread's own run of [`BLOCK`] indices,
    /// taken a run at a time (`table`: this table's name among the tables
    /// pushed into so). One counter for every thread, and a slot beside
    /// another thread's, are lines each push takes from another core:
    /// values made on eight threads cost eight times one's. The runs begun
    /// and not filled are slots never set.
    pub(crate) fn push_own(&self, table: u64, mut x: T) -> usize {
        thread_local! {
            static RUN: std::cell::Cell<(u64, usize, usize)> = const { std::cell::Cell::new((0, 0, 0)) };
        }
        RUN.with(|run| {
            let (of, mut i, mut end) = run.get();
            if of != table {
                (i, end) = (0, 0);
            }
            loop {
                if i == end {
                    i = self.reserve_n(BLOCK);
                    end = i + BLOCK;
                }
                let at = i;
                i += 1;
                // (set already: an import placed it, `Table::place`)
                match self.chunk(at)[at & (CHUNK - 1)].set(x) {
                    Ok(()) => {
                        run.set((table, i, end));
                        return at;
                    }
                    Err(back) => x = back,
                }
            }
        })
    }

    /// None for an index not reserved or not yet set.
    pub(crate) fn get(&self, i: usize) -> Option<&T> {
        self.chunks.get(i >> CHUNK_BITS)?.get()?[i & (CHUNK - 1)].get()
    }

    /// Indices handed out so far (set or not).
    pub(crate) fn len(&self) -> usize {
        self.next.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Entries pushed by several threads each into its own run of indices
    /// ([`Table::push_own`]), of two tables in turn, one with entries placed
    /// where a run goes on: each index is one entry's, and has it.
    #[test]
    fn each_entry_pushed_has_its_own_index() {
        let (a, b): (Table<u64>, Table<u64>) = (Table::new(), Table::new());
        let first = a.push_own(1, 0);
        for i in 3..6 {
            a.place(first + i, 1_000_000 + i as u64);
        }
        let got: Vec<(bool, usize, u64)> = std::thread::scope(|s| {
            let hands: Vec<_> = (0..4u64)
                .map(|t| {
                    let (a, b) = (&a, &b);
                    s.spawn(move || {
                        (0..500u64)
                            .map(|k| {
                                let x = 1 + t * 1000 + k;
                                let on_a = k % 7 < 5;
                                let i = if on_a { a.push_own(1, x) } else { b.push_own(2, x) };
                                (on_a, i, x)
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            hands.into_iter().flat_map(|h| h.join().expect("a thread")).collect()
        });
        let mut seen = std::collections::HashSet::new();
        for (on_a, i, x) in got {
            assert!(seen.insert((on_a, i)), "index {i} twice");
            assert_eq!(if on_a { a.get(i) } else { b.get(i) }, Some(&x));
        }
        // (this thread's run goes on past the entries placed in it)
        let mine: Vec<usize> = (0..8).map(|k| a.push_own(1, 2_000_000 + k)).collect();
        for i in 3..6 {
            assert_eq!(a.get(first + i), Some(&(1_000_000 + i as u64)));
            assert!(!mine.contains(&(first + i)));
        }
    }
}
