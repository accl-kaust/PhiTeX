//! A first use: text that asks whether an item is in a comma list and,
//! where it is not, sets something up and adds it (microtype's set-up of a
//! font, `\\MT@font@list`):
//!
//! ```text
//! {… \MT@in@clist{x}\list \ifMT@inlist@ \else <block> \fi }
//! ```
//!
//! TeX runs the block once, at the first text that asks, and every later one
//! passes it over. Read as the question's answer, a run depended on whether
//! some text before it had asked: the pictures of a document ran one after
//! another, each on the fonts the one before had set up, and again when the
//! first text to use one no longer did (a citation's bold `?`, a number once
//! the bibliography is read back).
//!
//! What the group leaves is the same either way: the block's local
//! definitions go with the group, right after it, and its global ones are
//! what the first use made of them. So a run asks nothing. It runs the block
//! ([`Run::first_use_ask`]), leaves its definitions, the item appended only
//! where the list has not got it ([`IF_ABSENT`]), and records what makes that
//! TeX's state ([`Run::first_use_close`], `Ctx::note_first_use`): where the
//! list reaching it has the item, each of those definitions reaching it is
//! the one it made; where not, what the block read of them is as it was.
//!
//! The block runs on the fields as they are before a first use. A run whose
//! list has the item already (a picture's: it is what such a run saves) is
//! given those of them the block reads as the first use found them, which the
//! build keeps ([`FirstUses`]); where it keeps none, the question is read as
//! any other.
//!
//! A block that does anything else a passed-over one would not (typesets,
//! writes, reports, steps a register, ends elsewhere) is none: its question
//! is read, for that item from then on.

use phitex_defuse::{Field, FxHashMap, FxHashSet, Step, ValueId};

use crate::expand::ELSE_CODE;
use crate::run::{R, Run};
use crate::state::Loc;
use crate::val::{Tok, toks_value};

/// Before an item appended to a list only where the list has not got it
/// ([`append_to`]): past the last character, so that no text holds it.
pub(crate) const IF_ABSENT: u32 = 0x0011_FF01;

fn mark() -> Tok {
    Tok::ch(12, IF_ABSENT)
}

fn comma(t: &Tok) -> bool {
    t.cat() == Some(12) && t.chr() == u32::from(b',')
}

/// `toks` appended to a comma list's `body`, an item marked [`IF_ABSENT`]
/// only where `body` has not got it.
pub(crate) fn append_to(body: &mut Vec<Tok>, toks: &[Tok]) {
    let m = mark();
    let mut rest = toks;
    while let Some(i) = rest.iter().position(|&t| t == m) {
        body.extend_from_slice(&rest[..i]);
        let item = &rest[i + 1..];
        let n = item.iter().position(comma).unwrap_or(item.len());
        if !body.split(comma).any(|x| x == &item[..n]) {
            body.extend_from_slice(&item[..(n + 1).min(item.len())]);
        }
        rest = &item[(n + 1).min(item.len())..];
    }
    body.extend_from_slice(rest);
}

/// Whether appended tokens hold `item`.
pub(crate) fn appended_has(toks: &[Tok], item: &[Tok]) -> bool {
    let m = mark();
    toks.split(comma)
        .any(|x| x.strip_prefix(&[m]).unwrap_or(x) == item)
}

/// A list's field and an item's key.
type Use = (Field, ValueId);

/// What a build keeps of its first uses, of one epoch of its values.
#[derive(Default)]
pub(crate) struct FirstUses {
    epoch: u64,
    /// The fields each read and then defined, as it found them.
    found: FxHashMap<Use, Vec<(Field, Option<ValueId>)>>,
    /// Those whose text is no block, or did not come out as the first one's
    /// ([`FAILS`] times).
    none: FxHashSet<Use>,
    fails: FxHashMap<Use, u32>,
}

/// How often a run's block may come out other than what reaches it (the first
/// use's own run on its way) before its question is read.
const FAILS: u32 = 3;

/// Where a run is in a block.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Stage {
    /// The question answered: its conditional next.
    Asked,
    In,
    /// Past its `\\fi`: the group's end next.
    Past,
}

/// The block a run is in.
pub(crate) struct Block {
    of: Use,
    loc: Loc,
    item: Vec<Tok>,
    /// The conditional's name.
    test: String,
    stage: Stage,
    /// It was given the fields as the first use found them.
    given: Vec<(Field, Option<ValueId>)>,
    gave: bool,
    appended: bool,
    /// What it did that a block does not.
    not: Option<&'static str>,
    reads: usize,
    mark: crate::state::Mark,
    contribs: usize,
    kids: usize,
    freads: usize,
    vals: usize,
    streams: usize,
    nest: usize,
    items: usize,
    after: usize,
    conds: usize,
    /// The commands and macro calls at the last step.
    clock: (u64, u64),
}

fn trace() -> bool {
    crate::exec::obs_flag!("PHITEX_FIRST_USE_TRACE")
}

impl Run<'_, '_> {
    fn first_uses<T>(&self, f: impl FnOnce(&mut FirstUses) -> T) -> T {
        use crate::exec::LockWait as _;
        let mut m = self.ops.first_uses.locked();
        let e = self.v.epoch();
        if m.epoch != e {
            *m = FirstUses {
                epoch: e,
                ..FirstUses::default()
            };
        }
        f(&mut m)
    }

    fn items_in_nest(&self) -> usize {
        self.nest.iter().map(|l| l.list.len()).sum()
    }

    fn pic_streams(&self) -> usize {
        self.pic_child.as_ref().map_or(0, |p| p.streams.len())
    }

    /// The question whether `item` is in the comma list `list`, a switch
    /// `test` told of it: `Some(false)` where the run goes into the block as
    /// the first to ask, nothing read of the answer; none where it is to be
    /// read ([`Run::clist_has`]).
    pub(crate) fn first_use_ask(&mut self, list: Tok, item: &[Tok], test: &str) -> R<Option<bool>> {
        let op = self.cx.op();
        let pic = op == self.ops.pic;
        if self.first_use.is_some()
            || !(pic || op == self.ops.exec || op == self.ops.resume)
            || self.interp.is_some()
            || self.rec_load
            || self.rb.is_some()
            || self.lt.sink.is_some()
            || !self.csname_defer.is_empty()
            || self.nest.last().is_none_or(|l| l.group == 0)
        {
            return Ok(None);
        }
        let v = self.v;
        let Some(loc) = self.mean_loc(list) else {
            return Ok(None);
        };
        if self.st.load_state(loc) != 0
            || self.lazy_pre(loc)
            || self
                .appending
                .iter()
                .any(|x| x.0 == loc && appended_has(&x.1, item))
        {
            return Ok(None);
        }
        let f = self.loc_field(loc);
        let of = (f, toks_value(v, item));
        let (none, found) = self.first_uses(|m| (m.none.contains(&of), m.found.get(&of).cloned()));
        if none || (pic && self.pic_overlay_has(f)?) {
            return Ok(None);
        }
        let proj = Step::Proj(self.ops.clist_proj);
        let not = self
            .cx
            .path(&[proj, Step::Has(v.str(crate::val::CLIST_NOT))]);
        if self.cx.read_path(f, not)? != Some(v.bool(false)) {
            return Ok(None);
        }
        let has = self.cx.path(&[proj, Step::Has(of.1)]);
        let there = self.cx.peek_path(f, has)? == Some(v.bool(true));
        let given = if pic { found } else { None };
        if there && given.is_none() {
            return Ok(None);
        }
        let gave = given.is_some();
        let given = given.unwrap_or_default();
        let mut locs = Vec::with_capacity(given.len());
        for &(g, x) in &given {
            let l = self.loc_of(g);
            if self.st.touched_at_all(l) || self.lazy_pre(l) || self.pic_overlay_has(g)? {
                return Ok(None);
            }
            locs.push((l, x));
        }
        for (l, x) in locs {
            self.st.preload(v, l, x);
        }
        self.first_use = Some(Box::new(Block {
            of,
            loc,
            item: item.to_vec(),
            test: test.to_owned(),
            stage: Stage::Asked,
            given,
            gave,
            appended: false,
            not: None,
            reads: self.cx.reads_len(),
            mark: self.st.mark(),
            contribs: self.contribs.len(),
            kids: self.kids.len(),
            freads: self.fread.len(),
            vals: self.appending_vals.len(),
            streams: self.pic_streams(),
            nest: self.nest.len(),
            items: self.items_in_nest(),
            after: self.nest.last().map_or(0, |l| l.ag.len()),
            conds: self.conds.len(),
            clock: (self.cmds, self.exps),
        }));
        Ok(Some(false))
    }

    /// A conditional begun with `tok`, `skipped` tokens passed over to an
    /// `\\else` (none where its first branch is taken): the question's own,
    /// its first branch empty, opens the block.
    pub(crate) fn first_use_if(&mut self, tok: Tok, skipped: Option<u64>) {
        let (cmds, exps, conds) = (self.cmds, self.exps, self.conds.len());
        let to_else = self.cur.chr == ELSE_CODE;
        let Some(b) = self.first_use.as_mut() else {
            return;
        };
        if b.stage != Stage::Asked {
            return;
        }
        // (since the answer: the call's own `\\def`, the switch's macro and
        // its `\\let`, and this)
        let ok = conds == b.conds + 1
            && skipped == Some(1)
            && to_else
            && tok.as_cs().is_some_and(|c| c.name() == b.test)
            && cmds - b.clock.0 <= 4
            && exps - b.clock.1 <= 1;
        b.stage = Stage::In;
        if !ok {
            b.not = b.not.or(Some("its question is not asked next"));
        }
    }

    /// A `\\fi` read, its conditional off the stack.
    pub(crate) fn first_use_fi(&mut self) {
        let (now, conds) = ((self.cmds, self.exps), self.conds.len());
        if let Some(b) = self.first_use.as_mut()
            && b.stage == Stage::In
            && b.conds == conds
        {
            b.stage = Stage::Past;
            b.clock = now;
        }
    }

    /// What an `\\xdef` appends to list `loc`, `toks`, as the run keeps it:
    /// the block's own item marked.
    pub(crate) fn first_use_append(&mut self, loc: Loc, toks: Vec<Tok>) -> Vec<Tok> {
        let Some(b) = self.first_use.as_mut().filter(|b| b.loc == loc) else {
            return toks;
        };
        let own = !b.appended
            && b.stage == Stage::In
            && toks
                .split_last()
                .is_some_and(|(c, x)| comma(c) && x == b.item);
        if !own {
            b.not = b.not.or(Some("it appends something else"));
            return toks;
        }
        b.appended = true;
        let mut out = Vec::with_capacity(toks.len() + 1);
        out.push(mark());
        out.extend(toks);
        out
    }

    /// The innermost group closes, its definitions still in force: the
    /// block's, if it was opened in it.
    pub(crate) fn first_use_close(&mut self) {
        if self
            .first_use
            .as_ref()
            .is_some_and(|b| self.nest.len() <= b.nest)
            && let Some(b) = self.first_use.take()
            && let Err(h) = self.first_use_end(*b)
        {
            self.raise(h);
        }
    }

    /// The run ends: a block it is in did not.
    pub(crate) fn first_use_cut(&mut self) -> R<()> {
        match self.first_use.take() {
            Some(mut b) => {
                b.not = b.not.or(Some("the run ends in it"));
                self.first_use_end(*b)
            }
            None => Ok(()),
        }
    }

    fn first_use_end(&mut self, mut b: Block) -> R<()> {
        let v = self.v;
        let globals = self.st.globals_since(b.mark, v);
        if globals.is_none() {
            b.not = b.not.or(Some("it hides a definition of its own"));
        }
        if b.not.is_none() {
            b.not = self.first_use_not(&b);
        }
        // (its definitions, each with what it read of it before)
        let mut values = Vec::with_capacity(globals.as_ref().map_or(0, Vec::len));
        for g in globals.unwrap_or_default() {
            let f = self.loc_field(g.loc);
            let other = match b.given.iter().find(|x| x.0 == f) {
                Some(x) => Some(x.1),
                None => g.read,
            };
            if g.loc == b.loc
                || g.before
                || g.now
                    .is_some_and(|x| phitex_defuse::alias_of(v, x).is_some())
            {
                b.not = b.not.or(Some("it defines what the run had bound"));
            }
            values.push((f, g.now, other));
        }
        if !b.given.iter().all(|x| values.iter().any(|y| y.0 == x.0)) {
            b.not = b.not.or(Some("it leaves what it was given"));
        }
        if self.cx.op() == self.ops.pic {
            for &(f, ..) in &values {
                if b.not.is_none() && self.pic_overlay_has(f)? {
                    b.not = Some("it defines what the figure bound");
                }
            }
        }
        if trace() {
            eprintln!(
                "first-use: node {} {} of {}: {} ({} fields, {} it read, given {})",
                self.cx.node().raw(),
                v.render(b.of.1).chars().take(80).collect::<String>(),
                crate::val::field_name(v, b.of.0),
                b.not.unwrap_or("a block"),
                values.len(),
                values.iter().filter(|x| x.2.is_some()).count(),
                b.gave,
            );
        }
        if b.not.is_some() {
            self.first_uses(|m| m.none.insert(b.of));
            if b.gave {
                return Err(crate::run::Halt::Stop(self.cx.run_again()));
            }
            // (it ran as the first to ask, and depends on being so)
            let has = self
                .cx
                .path(&[Step::Proj(self.ops.clist_proj), Step::Has(b.of.1)]);
            self.cx.note_path(b.of.0, has, Some(v.bool(false)))?;
            return Ok(());
        }
        if !b.gave {
            // (a field read before the block keeps that read, and one read in
            // it in part, its class, is no first use's)
            for x in &values {
                if x.2.is_some() {
                    self.cx.unread_since(b.reads, x.0);
                }
            }
            let found: Vec<_> = values
                .iter()
                .filter_map(|&(f, _, x)| Some((f, x?)))
                .collect();
            self.first_uses(|m| m.found.insert(b.of, found));
        }
        let holds = self
            .cx
            .note_first_use(b.of.0, self.ops.clist_proj, b.of.1, &values)?;
        if !holds && b.gave {
            self.first_uses(|m| {
                let n = m.fails.entry(b.of).or_default();
                *n += 1;
                if *n >= FAILS {
                    m.none.insert(b.of);
                }
            });
            return Err(crate::run::Halt::Stop(self.cx.run_again()));
        }
        Ok(())
    }

    /// What `b`, its group closing, did that a block does not.
    fn first_use_not(&self, b: &Block) -> Option<&'static str> {
        let on = |yes: bool, what| yes.then_some(what);
        on(b.stage != Stage::Past, "its conditional did not end")
            .or(on(
                self.nest.len() != b.nest || self.conds.len() != b.conds,
                "the groups are not its own",
            ))
            .or(on(
                self.exps != b.clock.1 || self.cmds - b.clock.0 > 2,
                "its group does not end after it",
            ))
            .or(on(!b.appended, "it does not add the item"))
            .or(on(self.contribs.len() != b.contribs, "it contributes"))
            .or(on(
                self.kids.len() != b.kids || self.pic_streams() != b.streams,
                "it writes",
            ))
            .or(on(self.fread.len() != b.freads, "it reads a file"))
            .or(on(
                self.appending_vals.len() != b.vals,
                "it appends a value",
            ))
            .or(on(
                self.items_in_nest() != b.items
                    || self.nest.last().map_or(0, |l| l.ag.len()) != b.after,
                "it typesets",
            ))
            .or(on(!self.st.steps_as_at(b.mark), "it steps a register"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toks(s: &str) -> Vec<Tok> {
        s.chars()
            .map(|c| {
                if c == '?' {
                    mark()
                } else {
                    Tok::ch(12, u32::from(c))
                }
            })
            .collect()
    }

    #[test]
    fn a_marked_item_is_appended_where_the_list_has_not_got_it() {
        for (list, more, want) in [
            ("", "?a,", "a,"),
            ("a,", "?a,", "a,"),
            ("ab,", "?a,", "ab,a,"),
            ("a,", "b,?a,?c,d,", "a,b,c,d,"),
            ("a,", "?b,?b,", "a,b,"),
            ("a,", "a,", "a,a,"),
        ] {
            let mut l = toks(list);
            append_to(&mut l, &toks(more));
            assert_eq!(l, toks(want), "{list} and {more}");
        }
        assert!(appended_has(&toks("b,?a,"), &toks("a")));
        assert!(!appended_has(&toks("b,?ab,"), &toks("a")));
    }
}
