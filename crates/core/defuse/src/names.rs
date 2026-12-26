//! The ids an earlier build of a like text gave its nodes, given to the same
//! nodes of this one ([`crate::Engine::set_ids`]).
//!
//! An id is part of what nodes are placed with, of the names of fields and of
//! values, so what an earlier build's nodes read and made means the same here
//! only where a node has the id it had there. Two texts' nodes are laid side
//! by side: those pushed, in their order, and each placer's placements, in
//! theirs. A node's name ([`crate::Engine::node_name`]) is its operation and
//! arguments without where its text stands; one text has many nodes of one
//! name (its blank lines), told apart by what stands beside them ([`align`]).

use crate::lock::Mx;
use crate::values::{FxHashMap, FxHashSet};

/// An earlier build's node: its placer's id plus one (0: pushed), its name
/// and its id. In their order, those of one placer in the order it placed them.
pub type NamedId = (u64, u64, u64);

/// The ids given ([`crate::Engine::set_ids`]).
pub(crate) struct Ids {
    /// By placer.
    of: FxHashMap<u64, Vec<(u64, u64)>>,
    /// By name, whoever placed them.
    named: FxHashMap<u64, Vec<u64>>,
    taken: Mx<FxHashSet<u64>>,
}

impl Ids {
    pub(crate) fn new(ids: &[NamedId]) -> Ids {
        let mut x = Ids {
            of: FxHashMap::default(),
            named: FxHashMap::default(),
            taken: Mx::new(FxHashSet::default()),
        };
        for &(p, name, id) in ids {
            x.of.entry(p).or_default().push((name, id));
            x.named.entry(name).or_default().push(id);
        }
        x
    }

    /// The ids of the nodes `names`, placed by `placer` (its id plus one, 0:
    /// pushed) in that order: for each, that of the node it stands for there,
    /// given once; else that of the one node of its name, whoever placed it.
    /// For those to be made (`new`) alone: the others have theirs.
    pub(crate) fn take(&self, placer: u64, names: &[u64], new: &[bool]) -> Vec<Option<u64>> {
        let old = self.of.get(&placer).map_or(&[][..], |v| v);
        let olds: Vec<u64> = old.iter().map(|x| x.0).collect();
        let at = align(&olds, names);
        let mut taken = self.taken.lock();
        at.into_iter()
            .zip(names.iter().zip(new))
            .map(|(i, (name, new))| {
                if !new {
                    return None;
                }
                let id = match i {
                    Some(i) => old[i].1,
                    None => match self.named.get(name).map(Vec::as_slice) {
                        Some(&[id]) => id,
                        _ => return None,
                    },
                };
                taken.insert(id).then_some(id)
            })
            .collect()
    }

    /// The id of one more node of `name` placed by `placer`: the first not
    /// given yet.
    pub(crate) fn take_one(&self, placer: u64, name: u64) -> Option<u64> {
        let mut taken = self.taken.lock();
        let of = self.of.get(&placer).into_iter().flatten();
        let id = of.filter(|x| x.0 == name).map(|x| x.1).find(|id| !taken.contains(id))?;
        taken.insert(id);
        Some(id)
    }
}

/// Two sequences of names side by side: for each of `new`, the place in `old`
/// it stands for. Names alone of their kind on both sides are the same,
/// wherever they went; from the ends and from each such pair on, forwards and
/// then backwards, neighbours of one name are the same too; what is left goes
/// by name in order (after P. Heckel, "A technique for isolating differences
/// between files", 1978: linear, and a part moved stays one).
pub(crate) fn align(old: &[u64], new: &[u64]) -> Vec<Option<usize>> {
    let mut to: Vec<Option<usize>> = vec![None; new.len()];
    let mut had = vec![false; old.len()];
    // (each name's count in the old, in the new, and its last place in the old)
    let mut seen: FxHashMap<u64, (u32, u32, usize)> = FxHashMap::default();
    for (i, x) in old.iter().enumerate() {
        let e = seen.entry(*x).or_default();
        e.0 += 1;
        e.2 = i;
    }
    for x in new {
        if let Some(e) = seen.get_mut(x) {
            e.1 += 1;
        }
    }
    for (j, x) in new.iter().enumerate() {
        if let Some(&(1, 1, i)) = seen.get(x) {
            to[j] = Some(i);
            had[i] = true;
        }
    }
    let pair = |to: &mut Vec<Option<usize>>, had: &mut Vec<bool>, i: usize, j: usize| {
        if to[j].is_none() && !had[i] && old[i] == new[j] {
            to[j] = Some(i);
            had[i] = true;
        }
    };
    if !old.is_empty() && !new.is_empty() {
        pair(&mut to, &mut had, 0, 0);
        for j in 1..new.len() {
            if let Some(i) = to[j - 1].map(|i| i + 1).filter(|&i| i < old.len()) {
                pair(&mut to, &mut had, i, j);
            }
        }
        pair(&mut to, &mut had, old.len() - 1, new.len() - 1);
        for j in (0..new.len() - 1).rev() {
            if let Some(i) = to[j + 1].and_then(|i| i.checked_sub(1)) {
                pair(&mut to, &mut had, i, j);
            }
        }
    }
    let mut left: FxHashMap<u64, Vec<usize>> = FxHashMap::default();
    for i in (0..old.len()).rev().filter(|&i| !had[i]) {
        left.entry(old[i]).or_default().push(i);
    }
    for (j, x) in new.iter().enumerate() {
        if to[j].is_none() {
            to[j] = left.get_mut(x).and_then(Vec::pop);
        }
    }
    to
}

#[cfg(test)]
mod tests {
    use super::align;

    fn of(old: &str, new: &str) -> Vec<Option<usize>> {
        let names = |s: &str| s.bytes().map(u64::from).collect::<Vec<_>>();
        align(&names(old), &names(new))
    }

    /// `.` is a blank line: which of many it is, its neighbours say.
    #[test]
    fn a_repeated_name_is_told_by_its_neighbours() {
        assert_eq!(of("a.b.c.d", "a.b.c.d"), (0..7).map(Some).collect::<Vec<_>>());
        // (one more part, its own blank new)
        assert_eq!(
            of("a.b.c.d", "a.x.b.c.d"),
            [
                Some(0),
                Some(1),
                None,
                None,
                Some(2),
                Some(3),
                Some(4),
                Some(5),
                Some(6)
            ]
        );
        // (one gone)
        assert_eq!(of("a.b.c.d", "a.c.d"), [Some(0), Some(1), Some(4), Some(5), Some(6)]);
        // (two parts change places, each with the blank after it)
        assert_eq!(
            of("a.b.c.d", "a.c.b.d"),
            [Some(0), Some(1), Some(4), Some(5), Some(2), Some(3), Some(6)]
        );
        assert_eq!(of("", "a"), [None]);
        assert_eq!(of("a", ""), []);
    }
}
