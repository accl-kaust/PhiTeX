//! Layer 2's side of the pages: a text piece on the main vertical list.
//!
//! - The candidates (§994's `build_page` calls) a piece passes, with
//!   what the builder reads of eqtb there ([`Run::finish_candidate`]).
//! - A piece ends at every candidate it can end at with more than blank
//!   input left (a cut, [`Run::fold_here`]): its rest is a [`Resume`]
//!   placed after it, after the finishers of the pages firing there,
//!   keyed by the piece and the candidate, its continuation a field the
//!   piece defines ([`cont_field`], [`Run::cont_encode`],
//!   [`Run::cont_state`]). A cut is how the text is divided into nodes;
//!   no page decides it.
//! - At its end a piece gives its profile and its items as units
//!   ([`Run::contribute_units`]) and defines what it leaves the next
//!   piece of the main list ([`Run::define_main_tail`]).
//! - A finisher of a page firing at a candidate inside a piece that
//!   could not end there runs its routine on the piece's state at the
//!   candidate (its check data, [`Run::preload_candidate`]), and the
//!   piece's later definitions stand over the routine's
//!   ([`Run::give_way`]).

use super::{
    BEFORE_PIECE, ContSaved, ContSlot, ContState, Ctx, Effect, Field, FoldState, GDef, Halt,
    IGNORE_DEPTH, InsertClass, Line, Loc, Locality, MayDefine, Operation, PAGE_FIELDS, PITEMS, Par,
    R, Run, Seg, Shared, State, Stop, ValueId, Values, glue_of, glue_value, group, int_of, list_of,
    nodes, ops, replaced, run_node, some, str_of, toks_of, toks_value,
};
use crate::state::AtVal;

/// What a run had done when it passed a candidate: at its end, a page
/// finishing at its last candidate finishes at the end of the piece iff
/// nothing of this changed after it; a finisher's check of a page
/// finishing at an earlier one takes what the run defined after it
/// (`stamp`, `gids`: [`State::defined_since_in_order`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "a candidate's four independent facts"
)]
pub(crate) struct CandMark {
    pub k: u32,
    pub stamp: u64,
    pub gids: u32,
    pub contribs: usize,
    pub kids: usize,
    pub lines: i64,
    /// The state table's shape at the candidate (definitions at the base
    /// level, saves, local definitions in groups, the clock) and the
    /// nest's depth: a group closed after the candidate restores without
    /// advancing the clock, and the page was finished inside it.
    pub sig: (usize, usize, usize, u64),
    pub nest: usize,
    /// Whether the run could end at the candidate, its rest a resume
    /// ([`Run::finish_candidate`]): not inside a group or a conditional
    /// of its own, with input left.
    pub cuttable: bool,
    /// Whether items came on the main list since the candidate before:
    /// a page can fire here (§994).
    pub fresh: bool,
    /// Whether a second pass can end the run here ([`Halt::Recut`]): a
    /// candidate it could cut at, or a paragraph's start on the main
    /// vertical list (the level just pushed, below it only groups of the
    /// run's that own no list; the continuation carrying the levels, the
    /// paragraph's list and the input `\everypar` left, §1091).
    pub restartable: bool,
    /// Whether a second pass can end the run here though a group or a
    /// conditional of its own is open (owning no list): the candidate a
    /// page fires at that the run read the page after
    /// ([`Run::order_after_own_page`]).
    pub open_cut: bool,
    /// Whether a second pass can end the run here at a paragraph's start
    /// inside conditionals of its own: the continuation carries them, as
    /// at a forced one (amsmath's display in `\ifmmode`'s `\else`); a
    /// read of the pages' objects after it ends here where a page fires
    /// ([`Run::order_after_pages`]).
    pub par_cut: bool,
}

/// The start of [`Run::order_after_pages`]' engine diagnostic.
pub(crate) const PAGES_OBJECTS_DEFECT: &str = "the pages' objects read in a piece after a candidate a page can fire at and no pass can end at";

impl Run<'_, '_> {
    /// Whether the run is on the main vertical list, at most a paragraph
    /// just begun above it (`nest_ptr <= 1` of §1091, §1200; `mode =
    /// vmode` of §1076, §1094, §1100, §1103, §812).
    pub(crate) fn at_outer(&mut self) -> R<bool> {
        // (a picture child builds a list of its own, never the main one)
        if self.pic_child.is_some() {
            // (a call's on the main list: a candidate is its parent's)
            self.call_looks(None);
            return Ok(false);
        }
        let base = self.base_mode()?;
        if base.lid != 0 || base.km != 1 {
            return Ok(false);
        }
        let owning: Vec<(i64, i32)> = self
            .nest
            .iter()
            .filter(|l| l.owns)
            .map(|l| (l.group, l.mode))
            .collect();
        // (§1145's `nest_ptr=1`: a display's math level right above the
        // outer vertical list, the paragraph before it broken into lines)
        Ok(match owning[..] {
            [] => true,
            [(g, m)] => (g == 0 && m.abs() == 102) || (g == group::MATH_SHIFT && m == 203),
            _ => false,
        })
    }

    /// A finish candidate: tex.web calls `build_page` here. The run
    /// notes what the builder reads of eqtb at this call (§987's page
    /// parameters, §1008's registers of the insertion classes it put on
    /// the list since the last candidate), then the candidate marker.
    /// At the candidate it is to stop at (its second pass after a cut),
    /// the run ends.
    pub(crate) fn finish_candidate(&mut self) -> R<()> {
        self.finish_candidate_at(false)
    }

    /// [`Run::finish_candidate`]; `newgraf`: the candidate of a
    /// paragraph's start (§1091), after its level is pushed, its indent
    /// box appended and `\everypar` put on the input; or of a display's
    /// start (§1145), its math level pushed and `\everydisplay` on the input.
    pub(crate) fn finish_candidate_at(&mut self, newgraf: bool) -> R<()> {
        if !self.at_outer()? {
            return Ok(());
        }
        let k = self.cand;
        // (§994: `build_page` with nothing contributed does nothing, so a
        // page fires only at a candidate with items contributed since the
        // one before: the last of this run, or for a resume's first one
        // the candidate its piece was cut at, where nothing was pending;
        // a piece's first candidate otherwise may see items an earlier
        // piece left after its last)
        // (a package load's first asks whether one did: a blank line of
        // its class's file in vertical mode, §1094, with nothing pending is
        // no place a page fires at nor the load is cut at. Cut there, a
        // class's record and its kept run, `crate::pkgrec`,
        // `crate::pkgmemo`, were of the few definitions before the line,
        // the rest a node nothing recorded)
        let fresh = match self.cand_marks.last() {
            Some(m) => self.main_items_since(m.contribs),
            None => {
                self.main_items_since(0)
                    || if self.rec_load {
                        self.pending_before()?
                    } else {
                        self.cx.op() != self.ops.resume
                    }
            }
        };
        self.note_candidate(k)?;
        self.cand += 1;
        // (or the candidate a second pass ends at, `Halt::Recut`)
        let can = self.cuttable_here();
        // (a paragraph's start: its level just pushed on top, below it
        // only groups the run opened on the main vertical list, which own
        // no list: the continuation carries every level, §1091's list
        // and the input `\everypar` left, as a cut inside such groups)
        // (a display's start, §1145, is one too: the paragraph before it
        // broken into lines, its math level just pushed on top, empty,
        // `\everydisplay` on the input; the routine of a page made to fire
        // there runs before the display and the rest of the paragraph,
        // which read what it defines: a `\marginpar` after the display
        // conses `\@currlist` as the routine of the one before left it)
        let par_start = newgraf
            && self.nest.split_last().is_some_and(|(top, below)| {
                top.owns
                    && (top.group == 0 || (top.group == group::MATH_SHIFT && top.mode == 203))
                    && below.iter().all(|l| !l.owns && l.group != 0)
            });
        let restartable = can || (par_start && self.conds.is_empty());
        let par_cut = par_start && !self.conds.is_empty();
        // (a rest of blank input makes no node: the piece runs it, spaces
        // and an empty line's `\par` in vertical mode, §1070)
        let open_cut = self.open_span() && self.cuttable_open();
        // (a paragraph's start where a page is made to fire: a penalty of
        // `eject_penalty` or less contributed since the candidate before,
        // pending until §1091's `build_page`; the routine runs there and
        // the rest of the paragraph reads what it sets (ltxgrid's
        // `\onecolumngrid`: a `\global\hsize` its routine sets on a
        // penalty an `\unvbox` left): the rest is a node after the page's
        // finisher, as at a forced candidate outside a paragraph; inside
        // conditionals of the run's own too, which the continuation
        // carries: amsmath's display begins in `\ifmmode`'s `\else`)
        let forced_par = par_start
            && (self.forced_since(self.cand_marks.last().map_or(0, |m| m.contribs))
                || (self.cand_marks.is_empty() && self.forced_pending_before()?));
        // (inside a group or a conditional of the run's own too, where a
        // continuation can carry them (`open_cut`, `par_cut`), once the
        // run has done `cut_min` commands, as at its text's end
        // (`crate::cut`): a page firing at a candidate the run went on
        // through is a second pass from the run's start to it, which is
        // so kept short (amsldoc -j1: 11 such, their first passes 1.36 M
        // commands, half the build's, 3.37 s where resuming at a
        // checkpoint made 2.95 s); at every such candidate, the nodes'
        // overhead was more than that (4.4 s))
        let long = self.cmds >= self.ops.cut_min.load(std::sync::atomic::Ordering::Relaxed);
        let mut span_ok = long && (open_cut || par_cut);
        // (where the state there is one a continuation carries, as at the
        // text's end, [`Run::open_state_refusal`]: a run reading a file
        // back through its child, hypdoc's `.hd`, cut there lost the
        // child, and the names it read after were the engine's)
        if span_ok
            && !(can || forced_par)
            && let Some(why) = self.open_state_refusal()
        {
            if crate::exec::obs_flag!("PHITEX_CUT_TRACE") {
                eprintln!(
                    "cut: node {} at candidate {k} inside its own span: none ({why})",
                    self.cx.node().raw()
                );
            }
            span_ok = false;
        }
        let cuttable = fresh
            && (((can || forced_par || span_ok) && !self.rest_blank()?)
                || ((restartable || open_cut || par_cut || forced_par) && self.stop_at == Some(k)));
        self.cand_marks.push(CandMark {
            k,
            stamp: self.st.stamp(),
            gids: self.st.gid_mark(),
            contribs: self.contribs.len(),
            kids: self.kids.len(),
            lines: self.lines_entered,
            sig: self.st.sig(),
            nest: self.nest.len(),
            cuttable,
            fresh,
            restartable,
            open_cut,
            par_cut,
        });
        self.st.mark_candidate();
        if fresh {
            self.note_page_regs_held();
        }
        if crate::exec::obs_flag!("PHITEX_CAND_TRACE") {
            self.trace_candidate(k, newgraf, fresh, cuttable);
        }
        // (every candidate with text after it is a cut, as every
        // paragraph end is: the rest of the piece is a continuation
        // placed after it, after the finisher of a page firing there,
        // which reads the state there forward and what a routine leaves.
        // Nothing decides it after the piece: no page's finisher reaches
        // back into the piece it fires in)
        // (inside a group or a conditional of the run's own as well, where
        // the continuation carries them, above; where it cannot, the piece
        // runs on through the candidate, and a page firing there has its
        // finisher run on the piece's state there, [`Run::preload_candidate`])
        if cuttable {
            if self.open_span() && crate::exec::obs_flag!("PHITEX_PAGE_TRACE") {
                eprintln!(
                    "page-trace: node {} cut inside its own span at candidate {k}: nest {:?} conds {}",
                    self.cx.node().raw(),
                    self.nest
                        .iter()
                        .map(|l| (l.group, l.owns))
                        .collect::<Vec<_>>(),
                    self.conds.len()
                );
            }
            self.cut = Some(k);
            return Err(Halt::Cut);
        }
        // (the run goes on past it: the routine of a page firing here
        // runs before the text after it, wherever it is: a candidate of
        // nothing contributed fires no page, §994)
        if fresh {
            self.note_engine_reads();
            self.st.mark_past(k);
            self.apply_fire_conflict(k)?;
        }
        Ok(())
    }

    /// A candidate the run goes on past: what the routine of a page
    /// firing there did that the run used ([`super::FIRE_CONFLICT`], that
    /// page's finisher's), in force here, as TeX's text after the routine
    /// has it: its global values, the box registers it used up, and its
    /// `\\aftergroup` tokens, read next (§1100, after this `build_page`).
    /// None of it is the run's own definition: the finisher, after the
    /// run, defines it, and readers after the run are asked again only
    /// where a value changed.
    fn apply_fire_conflict(&mut self, k: u32) -> R<()> {
        let op = self.cx.op();
        if !((op == self.ops.exec || op == self.ops.resume) && (self.top || self.doc))
            || self.interp.is_some()
        {
            return Ok(());
        }
        let v = self.v;
        let f = super::fire_conflict_field(v, self.cx.node(), k);
        let at = phitex_defuse::At::End(self.cx.unit());
        let phitex_defuse::FieldAt::Def(x, _) = self.cx.read_at(f, at)? else {
            return Ok(());
        };
        let after = v.field(super::RTN_AFTER);
        for e in list_of(v, x) {
            let ys = list_of(v, e);
            let Some(&f) = ys.first() else { continue };
            let (f, x) = (Field(f), ys.get(1).copied());
            if crate::exec::obs_flag!("PHITEX_FIRE_TRACE") {
                eprintln!(
                    "fire-apply: node {} candidate {k}: {}",
                    self.cx.node().raw(),
                    crate::val::field_name(v, f)
                );
            }
            if f == after {
                self.back_toks(toks_of(v, x));
                continue;
            }
            if let Some(n) = super::box_reg_of(v, f) {
                // (§1079: at the level of the binding, which the groups
                // keep or restore as TeX's)
                let b = x.and_then(|x| {
                    list_of(v, x)
                        .get(1)
                        .copied()
                        .filter(|&b| b != ValueId::UNIT)
                });
                self.modify_box_reg(n, b)?;
                continue;
            }
            let loc = self.loc_of(f);
            self.st.apply_global(v, loc, x);
            self.st.note_applied(loc);
        }
        Ok(())
    }

    /// Whether the pieces before this run contributed to the main list
    /// after the page builder's last call.
    fn pending_before(&mut self) -> R<bool> {
        let v = self.v;
        let since = self.eng_read(v.field(crate::build::MAIN_SINCE))?;
        Ok(since.is_some_and(|n| int_of(v, n) != 0))
    }

    /// Whether the pieces before this run left a page made to fire
    /// pending on the main list: their last item a penalty of
    /// `eject_penalty` or less contributed after the page builder's last
    /// call (§1005; an `\unvbox`'s, which calls no `build_page`, §1110),
    /// so this run's first candidate fires it. Read as that answer alone
    /// ([`crate::val::forced_projection`], compared with 1: none defined
    /// yet and a line box answer alike, so a piece run before the pieces
    /// ahead of it committed stands once they leave a box) and the count
    /// since that call.
    fn forced_pending_before(&mut self) -> R<bool> {
        use crate::build::MAIN_LAST;
        use phitex_defuse::Step;
        let v = self.v;
        let p = self
            .cx
            .path(&[Step::Proj(self.ops.forced_proj), Step::Eq(v.int(1))]);
        if self.cx.read_path(v.field(MAIN_LAST), p)? != Some(v.bool(true)) {
            return Ok(false);
        }
        self.pending_before()
    }

    /// What the builder reads of eqtb at candidate `k` noted on the main
    /// list (§987's page parameters, §1008's registers of the insertion
    /// classes put on it since the last candidate), then its marker.
    pub(crate) fn note_candidate(&mut self, k: u32) -> R<()> {
        let v = self.v;
        if self.st.take_page_params() {
            if crate::exec::obs_flag!("PHITEX_PAGE_TRACE") {
                eprintln!(
                    "page-trace: node {} candidate {k}: page params changed, vsize {}",
                    self.cx.node().raw(),
                    self.ipar(Par::vsize)?
                );
            }
            self.put_page_params()?;
        } else if k == 0 && !self.own_page_params_put() {
            // (the parameters reaching the piece, unless an item of it
            // already noted the ones it set, `Run::append`: that marker
            // is later in force and this one, after it, would undo it.
            // A resume holding a parameter's binding local to a group open
            // at its cut has it in its table only, not where the fold and
            // `Run::pin_reaching_page_params` read: its value given here,
            // the table's as nothing was set since the run began)
            if self.st.carries_page_param() {
                self.put_page_params()?;
            } else {
                self.put_page_params_reaching();
            }
        }
        for n in std::mem::take(&mut self.ins_pending) {
            // (the class's registers as this run left them when it
            // defined one; else as they reach the fold, read there:
            // `Run::resolve_page_params`)
            let own = self.ins_registers_defined(n);
            let m = if own.is_some() {
                self.ins_params_marker(n)?
            } else {
                v.list(vec![v.int(nodes::T_INS_PARAMS), v.int(i64::from(n))])
            };
            self.contribute("items", v.seq_unit(v.list(vec![v.int(0), m])));
        }
        // (with the line the builder is called at, as its node's text
        // has it: a routine run here reads it as `\inputlineno`, §1025's
        // input stack holding the file under the routine's tokens;
        // `nodes::build_page_line`)
        let mut m = vec![v.int(nodes::T_BUILD_PAGE), v.int(i64::from(k))];
        match self.line_mark() {
            (Some(n), ..) => m.extend([v.int(1), v.int(n)]),
            (None, _, _, Some((node, l))) => m.extend([
                v.int(2),
                v.int(i64::from_ne_bytes(node.to_ne_bytes())),
                v.int(i64::from(l)),
            ]),
            _ => {}
        }
        let m = v.list(m);
        self.contribute("items", v.seq_unit(v.list(vec![v.int(0), m])));
        Ok(())
    }

    /// Whether the run can end at the candidate it is at, its rest a
    /// resume (items contributed since the one before aside).
    pub(crate) fn cuttable_here(&mut self) -> bool {
        let op = self.cx.op();
        // (inside a group or a conditional of the run's own only where
        // the builder is made to fire: a penalty of `eject_penalty` or
        // less put on the list since the candidate before, §1005; the
        // routine runs there, and the rest reads what it defines (a page
        // so far saved in a box, a column height), so the rest is a
        // node after the routine. Never inside a list of the run's own)
        // (a paragraph's start is inside its own level, as any candidate
        // inside a span of the run's own: a page firing there is rare,
        // and its finisher runs on the state there,
        // [`Run::preload_candidate`]; one node a paragraph, not two)
        let open_ok = !self.open_span()
            || (self.nest.iter().all(|l| !l.owns && l.group != 0)
                && self.forced_since(self.cand_marks.last().map_or(0, |m| m.contribs)));
        (op == self.ops.exec || op == self.ops.resume)
            && (self.top || self.doc)
            && open_ok
            && self.has_input()
    }

    /// Whether the run could end at the candidate it is at inside groups
    /// or conditionals of its own, whatever forced the builder: the
    /// groups own no list, the continuation carries them.
    pub(crate) fn cuttable_open(&mut self) -> bool {
        let op = self.cx.op();
        (op == self.ops.exec || op == self.ops.resume)
            && (self.top || self.doc)
            && self.nest.iter().all(|l| !l.owns && l.group != 0)
            && self.has_input()
    }

    /// A read of the page (`\pagegoal`, `\pagetotal`, ...) after
    /// candidates of the run's own pages fire at (`ks`, in order): TeX ran
    /// those pages' routines there, and what the run reads after them (the
    /// page, what the routine set: LaTeX's `\vsize` for a float it placed)
    /// is the last one's. The run goes again from its start and ends at
    /// the last of them a pass can end at ([`Halt::Recut`]), its rest a
    /// resume placed after that page's finisher; it goes on past those
    /// before, their finishers run on its state there as at any candidate
    /// it goes on past ([`Run::preload_candidate`]). Ended at the first,
    /// the rest ran on to the read again past the next page's candidate
    /// and was cut there in turn, each rest a pass over what was left
    /// after it: circuitikz's index in `multicols`, read at its end, 16
    /// rests from 307 ms down to 69 ms one after another, 1.8 s of an
    /// edit's 2.7 s. Where the builder's pages after the first are not the
    /// settled ones (the routines gave something back), the rest reads
    /// the page after one of its own and is cut again.
    pub(crate) fn order_after_own_page(&mut self, ks: &[u32]) -> R<()> {
        let op = self.cx.op();
        let piece = (op == self.ops.exec || op == self.ops.resume) && (self.top || self.doc);
        if !piece || self.cut.is_some() || self.stop_at.is_some() {
            return Ok(());
        }
        let Some(m) = ks.iter().rev().find_map(|&k| {
            self.cand_marks
                .iter()
                .find(|m| m.k == k && m.fresh && (m.restartable || m.open_cut || m.par_cut))
        }) else {
            return Ok(());
        };
        let k = m.k;
        if crate::exec::obs_flag!("PHITEX_PAGE_TRACE") {
            eprintln!(
                "page-trace: node {} ends at candidate {k}: a read of the page after a page fired there",
                self.cx.node().raw()
            );
        }
        // (the read of the page that asked for it is the page_so_far just
        // made: it and what follows it are not the second pass's reads)
        self.recut_reads = self.page_read_mark;
        Err(Halt::Recut(k))
    }

    /// The location of field `f` where the run's reads of it can be
    /// dated ([`crate::state::read_by_position`]), without making one.
    fn dated_loc(&self, f: Field) -> Option<Loc> {
        let l = match self.ops.fields.loc_of(self.v, self.cx.values_epoch(), f) {
            Some(l) => Loc::try_from(l).ok()?,
            None => self.st.spill_of(f)?,
        };
        crate::state::read_by_position(l).then_some(l)
    }

    /// The fields the run read from the engine since it last looked, as
    /// read across every candidate before: what reads them by a way past
    /// the table (a skipped branch's class of a token, `\\ifdefined`)
    /// holds no binding the table could date.
    fn note_engine_reads(&mut self) {
        let n = self.cx.reads_len();
        if self.st.past_n() > 0 {
            for (_, f) in self.cx.fields_read_since(self.reads_noted) {
                if let Some(l) = self.dated_loc(f) {
                    self.st.note_read_elsewhere(l);
                }
            }
        }
        self.reads_noted = n;
    }

    /// At a pass's end (`ops::run_node`): the candidates of the run's own
    /// it went on past where a page can fire and a second pass can end
    /// (a paragraph's start, a candidate inside groups or conditionals of
    /// its own), and what it read across them. TeX runs the routine of a
    /// page firing there at that `build_page`, and the text after it reads
    /// every global the routine set (classicthesis-xe's `\\thepage` and
    /// LaTeX's `\\glb@currsize`, a shipout hook's macro); the run read
    /// every field at its own position, before the page's finisher. The
    /// finisher reads this ([`super::FIRE_USED`]) and, where its routine
    /// changed a field the run read across that candidate, defines
    /// [`super::FIRE_CONFLICT`], which asks the run again, and
    /// [`Run::apply_fire_conflict`] puts it in force at the candidate. A
    /// page whose routine changed only what the run did not read across its
    /// candidate changes nothing the run did: what the run read of those it
    /// bound itself after the candidate (`\\font@name`, every
    /// `\\selectfont`), and its later definitions stand over the routine's
    /// ([`Run::give_way`]). What the run put in force counts as read there:
    /// applying a routine's value is always what TeX does, and without it
    /// a field read only on the way the old value took would come and go
    /// with each run.
    ///
    /// What the run read in ways it cannot date
    /// ([`crate::state::read_by_position`]) counts as read across all its
    /// candidates.
    pub(crate) fn order_after_fires(&mut self) {
        let op = self.cx.op();
        let piece = (op == self.ops.exec || op == self.ops.resume) && (self.top || self.doc);
        if !piece || self.interp.is_some() {
            return;
        }
        let v = self.v;
        let ks = self.st.past_ks();
        if ks.is_empty() {
            return;
        }
        self.note_engine_reads();
        let ranges = self.fire_read_across(&ks);
        let node = self.cx.node();
        if crate::exec::obs_flag!("PHITEX_FIRE_TRACE") {
            eprintln!(
                "fire-pass: node {} past {ks:?}: {} ranges",
                node.raw(),
                ranges.len()
            );
        }
        let int = |k: u32| v.int(i64::from(k));
        let mut buckets = vec![Vec::new(); super::FIRE_USED_BUCKETS];
        for (f, a, b) in ranges {
            let ys: &mut Vec<ValueId> = &mut buckets[super::fire_used_bucket(v, f, self.rec_load)];
            ys.push(f);
            ys.push(int(a));
            ys.push(int(b));
        }
        // (a package load's lists by their fields' names, not by their ids'
        // order, which is the store's: the value is what the run did,
        // whatever build made it)
        for ys in &mut buckets {
            if self.rec_load && ys.len() > 3 {
                let mut es: Vec<(u64, [ValueId; 3])> = ys
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .map(|e| (v.digest(e[0]), *e))
                    .collect();
                es.sort_by_key(|e| e.0);
                *ys = es.into_iter().flat_map(|e| e.1).collect();
            }
        }
        let buckets = buckets.into_iter().map(|ys| v.list(ys)).collect();
        let passed = v.list(ks.iter().map(|&k| int(k)).collect());
        self.cx.define_with(
            super::fire_used_field(v, node),
            v.list(if self.rec_load {
                vec![v.list(buckets), passed, int(1)]
            } else {
                vec![v.list(buckets), passed]
            }),
            Locality::Global,
        );
    }

    /// Each stretch of candidates the run read a field across, sorted by
    /// field then candidate, merged: `(field, first k, last k)`.
    fn fire_read_across(&mut self, ks: &[u32]) -> Vec<(ValueId, u32, u32)> {
        let (first, last) = (ks[0], ks[ks.len() - 1]);
        let mut by: Vec<(ValueId, u32, u32)> = Vec::new();
        for (l, a, b) in self.st.reads_across() {
            let Some(xs) = ks.get(a as usize..(b as usize).min(ks.len())) else {
                continue;
            };
            let (Some(&from), Some(&to)) = (xs.first(), xs.last()) else {
                continue;
            };
            by.push((self.loc_field_peek(l).0, from, to));
        }
        // (what the run holds that it cannot date: all its candidates)
        let reads: Vec<Field> = self.cx.fields_read_since(0).map(|(_, f)| f).collect();
        for f in reads {
            if self.dated_loc(f).is_none() {
                by.push((f.0, first, last));
            }
        }
        let locs: Vec<Loc> = self
            .st
            .held_locs()
            .chain(self.st.defined_stamped().into_iter().map(|d| d.0))
            .collect();
        for l in locs {
            if !crate::state::read_by_position(l) {
                by.push((self.loc_field_peek(l).0, first, last));
            }
        }
        by.sort_unstable();
        let mut out: Vec<(ValueId, u32, u32)> = Vec::with_capacity(by.len());
        for (f, a, b) in by {
            match out.last_mut() {
                Some(x) if x.0 == f && a <= x.2 => x.2 = x.2.max(b),
                _ => out.push((f, a, b)),
            }
        }
        out
    }

    /// A read of the objects the pages shipped before this run
    /// (`crate::pdfout::page_offset`), or an object made whose number
    /// counts them (`crate::pdfprim`), in a piece that ran through a
    /// candidate a page can fire at: pdfTeX ships that page before the
    /// command, and the page builder, not this run, knows whether it
    /// fires. The run goes again from its start and ends at the first
    /// such candidate ([`Halt::Recut`], [`Run::finish_candidate`])
    /// whether or not a page fires there (the piece's boundaries are its
    /// text's alone), its rest a resume placed after the pages firing
    /// there, which reads their objects. Where no pass can end at it (inside a list of the
    /// run's own), the read stands where no page fires at the run's
    /// candidates ([`Run::page_fires_in_own`]). (`why`: the reader, for
    /// the trace.)
    ///
    /// The defect is an engine diagnostic of the run, which stands only
    /// where the settled line keeps the run: a run on a page state that
    /// moves since (a page firing at its candidate where the settled
    /// pages fire none) is gone with its diagnostic. A debug or observe
    /// build stops on one that stands ([`PAGES_OBJECTS_DEFECT`],
    /// `Build::settle`), not on a run's: a panic withholds the run's
    /// output, the pages it reads move again, and the line never
    /// settles (asmeconf at -j1).
    pub(crate) fn order_after_pages(&mut self, why: &str) -> R<()> {
        let op = self.cx.op();
        let piece = (op == self.ops.exec || op == self.ops.resume) && (self.top || self.doc);
        if !piece || self.cut.is_some() {
            return Ok(());
        }
        // (the reads before this one, the pages' objects' and the page so
        // far it may look at below: a second pass keeps those,
        // `Ctx::begin_again`)
        let before = self.cx.reads_len();
        let Some(m) = self.cand_marks.iter().find(|m| m.fresh) else {
            return Ok(());
        };
        let (k, restartable, open_cut) = (m.k, m.restartable, m.open_cut || m.par_cut);
        // (inside a span of the run's own: complete where no page fires
        // at any of the run's candidates, the page builder's fold over the
        // profiles to its own says: a read of the page state,
        // [`Feedback::PageSoFar`]; where a pass can end outside one, it
        // ends there whatever the pages do)
        if !restartable && !self.page_fires_in_own()? {
            return Ok(());
        }
        // (a page fires at one: a second pass can end inside groups or
        // conditionals of the run's own that own no list, the continuation
        // carrying them ([`CandMark::open_cut`]; a paragraph's start,
        // [`CandMark::par_cut`]): tex-vpat's resume cut inside four
        // conditionals, an `\item`'s object numbers read after its first
        // candidate; spath3's pgf `\immediate\pdfobj`)
        if !restartable && !open_cut {
            // (a candidate inside a list of the run's own no pass can end
            // at: a page firing there would be missing from the number)
            let msg = format!(
                "{PAGES_OBJECTS_DEFECT} ({why}, candidate {k}): a number here may miss that page's objects (node {})",
                self.cx.node().raw()
            );
            self.engine_diag(&msg);
            return Ok(());
        }
        if crate::exec::obs_flag!("PHITEX_PAGE_TRACE") {
            eprintln!(
                "page-trace: node {} ends at candidate {k}: a read of the pages' objects after it ({why})",
                self.cx.node().raw()
            );
        }
        self.recut_reads = before;
        Err(Halt::Recut(k))
    }

    /// The log's marks of where a page's routine ran ([`crate::log::order_fires`]):
    /// a piece's run, each candidate it went on past with more of its
    /// log after it ([`crate::log::FIRE_AT`], where that candidate
    /// stands among its contributions); a finisher, its events between
    /// [`crate::log::FIRE`] and [`crate::log::FIRE_END`], named by its
    /// page's piece and candidate. The candidate a run was cut at has
    /// nothing of the run after it: the finisher's place after the
    /// piece is TeX's there.
    pub(crate) fn mark_fire_points(&mut self) {
        let v = self.v;
        let log = v.field("log");
        let ev =
            |kind: &str, text: &str| v.seq_unit(v.list(vec![v.str(kind), v.str(text), v.int(-1)]));
        if self.cx.op() == self.ops.finish {
            let Some(p) = self.fin.as_ref().and_then(|f| f.page.as_ref()) else {
                return;
            };
            if !self.contribs.iter().any(|&(f, _)| f == log) {
                return;
            }
            let key = format!("{}:{}", p.at.raw(), p.k);
            self.contribs.insert(0, (log, ev(crate::log::FIRE, &key)));
            self.contribs.push((log, ev(crate::log::FIRE_END, &key)));
            return;
        }
        if self.cand_marks.is_empty() {
            return;
        }
        let me = self.cx.node().raw();
        // (from the last, so each mark's place among the contributions
        // stands as the run recorded it)
        let mut last_log = None;
        for (i, &(f, _)) in self.contribs.iter().enumerate() {
            if f == log {
                last_log = Some(i);
            }
        }
        let Some(last_log) = last_log else {
            return;
        };
        let marks: Vec<(u32, usize)> = self
            .cand_marks
            .iter()
            .filter(|m| self.cut != Some(m.k) && m.contribs <= last_log)
            .map(|m| (m.k, m.contribs))
            .collect();
        for &(k, at) in marks.iter().rev() {
            self.contribs
                .insert(at, (log, ev(crate::log::FIRE_AT, &format!("{me}:{k}"))));
        }
    }

    /// `PHITEX_CAND_TRACE`: the candidate `k` and what decided its cut.
    pub(crate) fn trace_candidate(&mut self, k: u32, newgraf: bool, fresh: bool, cuttable: bool) {
        let v = self.v;
        let op = self.cx.op();
        if self.cand_marks.len() == 1 {
            let args = self.cx.args();
            let first = args
                .first()
                .map(|&x| v.render(x))
                .unwrap_or_default()
                .chars()
                .take(160)
                .collect::<String>();
            eprintln!("cand-text: node {} {first}", self.cx.node().raw());
        }
        eprintln!(
            "cand: node {} op {} k {k} newgraf {newgraf} fresh {fresh} input {} nest {:?} conds {} forced {} cuttable {cuttable}",
            self.cx.node().raw(),
            if op == self.ops.exec {
                "exec"
            } else if op == self.ops.resume {
                "resume"
            } else {
                "other"
            },
            self.has_input(),
            self.nest
                .iter()
                .map(|l| (l.mode, l.group, l.owns))
                .collect::<Vec<_>>(),
            self.conds.len(),
            self.forced_since(
                self.cand_marks
                    .len()
                    .checked_sub(2)
                    .and_then(|i| self.cand_marks.get(i))
                    .map_or(0, |m| m.contribs)
            ),
        );
    }

    /// Whether this run put an item on the main list (a node, or the
    /// removal of one) in its contributions from the `from`-th on; the
    /// markers for the builder and the writer are not items.
    pub(crate) fn main_items_since(&self, from: usize) -> bool {
        let v = self.v;
        let f = v.field("items");
        self.contribs
            .get(from..)
            .unwrap_or_default()
            .iter()
            .filter(|&&(g, _)| g == f)
            .any(|&(_, s)| {
                v.seq_to_vec(s).iter().any(|&e| {
                    let xs = list_of(v, e);
                    xs.len() == 2
                        && int_of(v, xs[0]) == 0
                        && matches!(
                            nodes::tag(v, xs[1]),
                            0..=nodes::T_UNSET
                                | nodes::T_DELETE
                                | nodes::T_VBOX
                                | nodes::T_END
                                | nodes::T_ABORT
                        )
                })
            })
    }

    /// Whether this run put a penalty of `eject_penalty` or less on the
    /// main list in its contributions from the `from`-th on (§1005: the
    /// builder fires the page there, unless the page holds no box).
    pub(crate) fn forced_since(&self, from: usize) -> bool {
        let v = self.v;
        let f = v.field("items");
        self.contribs
            .get(from..)
            .unwrap_or_default()
            .iter()
            .filter(|&&(g, _)| g == f)
            .any(|&(_, s)| {
                v.seq_to_vec(s).iter().any(|&e| {
                    let xs = list_of(v, e);
                    xs.len() == 2
                        && int_of(v, xs[0]) == 0
                        && nodes::tag(v, xs[1]) == nodes::T_PENALTY
                        && list_of(v, xs[1])
                            .get(1)
                            .is_some_and(|&p| int_of(v, p) <= -10_000)
                })
            })
    }

    /// The siblings this run's text says it takes: an exec node's hint
    /// (`None` where the text does not say), a resume's guess (read with
    /// its continuation, [`Run::cont_guess`]).
    pub(crate) fn claim_guess(&self) -> Option<usize> {
        let v = self.v;
        let args = self.cx.args();
        let op = self.cx.op();
        if op == self.ops.resume {
            return self.cont_guess;
        }
        if op != self.ops.exec {
            return None;
        }
        crate::hints::hint_of_args(&self.ops.hints, v, args)
            .bound
            .as_ref()
            .and_then(|b| b.claim)
    }

    /// Whether this run put a page parameter marker on the main list.
    pub(crate) fn own_page_params_put(&self) -> bool {
        let v = self.v;
        self.own_outer_items()
            .iter()
            .any(|&x| nodes::tag(v, x) == nodes::T_PAGE_PARAMS)
    }

    /// The items this run put on the main list, in order (its `items`
    /// contributions tagged with list 0).
    pub(crate) fn own_outer_items(&self) -> Vec<ValueId> {
        let v = self.v;
        let f = v.field("items");
        let mut out = Vec::new();
        for &(g, s) in &self.contribs {
            if g != f {
                continue;
            }
            for e in v.seq_to_vec(s) {
                let xs = list_of(v, e);
                if xs.len() == 2 && int_of(v, xs[0]) == 0 {
                    out.push(xs[1]);
                }
            }
        }
        out
    }

    /// The files this run wrote, opened or closed (its `streams`
    /// contributions from the `from`-th contribution on), as the fields
    /// `wstream:<name>`: a page finishing at a candidate before them
    /// ships its `\write`s before them in TeX's order ([`Run::check_data`]).
    /// (The line of PDF records is ordered by the link instead: a
    /// piece's records carry their candidate, `pdfout::order_line`.)
    pub(crate) fn streams_since(&self, from: usize) -> Vec<Field> {
        let v = self.v;
        let f = v.field("streams");
        let mut out: Vec<Field> = Vec::new();
        for &(g, x) in self.contribs.get(from..).unwrap_or_default() {
            if g != f {
                continue;
            }
            for e in v.seq_to_vec(x) {
                // (an entry tagged with its page: its own; a candidate
                // marker: none)
                if crate::api::is_cand_marker(v, e) {
                    continue;
                }
                let entry = list_of(v, crate::api::stream_entry(v, e));
                if let Some(&n) = entry.first() {
                    let w = v.field(&format!("wstream:{}", str_of(v, n)));
                    if !out.contains(&w) {
                        out.push(w);
                    }
                }
            }
        }
        out
    }

    /// A `T_INS_PARAMS` marker with class `n`'s registers as this run
    /// sees them (§1008).
    pub(crate) fn ins_params_marker(&mut self, n: u16) -> R<ValueId> {
        let c = self.insert_class(n)?;
        Ok(self.ins_marker(n, &c))
    }

    /// A `T_INS_PARAMS` marker with class `n`'s registers `c`.
    pub(crate) fn ins_marker(&self, n: u16, c: &InsertClass) -> ValueId {
        let v = self.v;
        v.list(vec![
            v.int(nodes::T_INS_PARAMS),
            v.int(i64::from(n)),
            v.int(c.box_height_plus_depth.map_or(-1, i64::from)),
            v.int(i64::from(c.box_is_hbox)),
            v.int(i64::from(c.count)),
            v.int(i64::from(c.dimen)),
            glue_value(v, &c.skip),
        ])
    }

    /// Whether this run defined one of class `n`'s registers (its box,
    /// `\count`, `\dimen` or `\skip`), and if so whether its box is one.
    pub(crate) fn ins_registers_defined(&mut self, n: u16) -> Option<bool> {
        let bl = self.box_loc(i64::from(n));
        if self.st.defined_after(bl, 0) {
            return Some(true);
        }
        let any = (0..3).any(|r| {
            let l = self.reg_loc(r, i32::from(n));
            self.st.defined_after(l, 0)
        });
        any.then_some(false)
    }

    pub(crate) fn insert_class(&mut self, n: u16) -> R<InsertClass> {
        // (its box as the builder sees it, its shape: not the box itself,
        // which a routine before rebuilt from other text)
        let b = self.box_shape(i32::from(n))?;
        let v = self.v;
        Ok(InsertClass {
            box_height_plus_depth: b.map(|b| b.1),
            box_is_hbox: b.is_some_and(|b| b.0),
            count: self.reg_int(0, n)?,
            dimen: self.reg_int(1, n)?,
            skip: glue_of(v, self.reg(2, i32::from(n))?),
        })
    }

    /// The `[tag]` page parameter markers of `raw` (the parameters
    /// reaching the piece, [`Run::put_page_params_reaching`]) given their
    /// values, when the piece defined a page parameter itself: the
    /// marker means the values in force where the piece began, and both
    /// the run's own state at its end and the fold after it hold the
    /// piece's later values (multicol sets `\vsize`: a first pass and a
    /// pass stopped at the candidate resolved them differently and never
    /// agreed). A piece that leaves them alone reads nothing here.
    pub(crate) fn pin_reaching_page_params(&mut self, raw: &mut [ValueId]) -> R<()> {
        let v = self.v;
        let names = [
            "param:vsize",
            "param:maxdepth",
            "param:topskip",
            "param:holdinginserts",
            "param:savingvdiscards",
        ];
        let mut defined = false;
        for n in names {
            let l = self.loc_of(v.field(n));
            if self.st.defined_after(l, 0) {
                defined = true;
            }
        }
        let has = raw
            .iter()
            .any(|&x| nodes::tag(v, x) == nodes::T_PAGE_PARAMS && list_of(v, x).len() == 1);
        if !defined || !has {
            return Ok(());
        }
        let mut xs = Vec::with_capacity(4);
        for n in names {
            xs.push(self.eng_read(v.field(n))?);
        }
        let int = |x: Option<ValueId>| x.map_or(0, |x| int_of(v, x));
        let marker = v.list(vec![
            v.int(nodes::T_PAGE_PARAMS),
            v.int(int(xs[0])),
            v.int(int(xs[1])),
            glue_value(v, &glue_of(v, xs[2])),
            v.int(int(xs[3])),
            v.int(int(xs[4])),
        ]);
        for x in raw.iter_mut() {
            if nodes::tag(v, *x) == nodes::T_PAGE_PARAMS && list_of(v, *x).len() == 1 {
                *x = marker;
            }
        }
        Ok(())
    }

    /// The run's end on the page. A piece with items for the main list
    /// defines what it leaves the next piece of the main list
    /// ([`Run::define_main_tail`]), gives its
    /// profile and its items as units ([`Run::contribute_units`]); its
    /// own run never reads
    /// the page. A piece whose run ended at a page-builder candidate with
    /// input after it leaves the rest to a resume piece
    /// ([`Run::fold_here`], spec-final A1). A piece with nothing
    /// for the main list touches nothing. A finisher's end defines what
    /// its routine gives back ([`RTN`]).
    pub(crate) fn page_fold(&mut self) -> R<()> {
        let op = self.cx.op();
        let piece = (op == self.ops.exec || op == self.ops.resume) && (self.top || self.doc);
        let fin = op == self.ops.finish;
        if !piece && !fin {
            return Ok(());
        }
        // (`\end` inside groups: what they own goes to the main list)
        if self.rd.claim_rest {
            self.end_open();
        }
        let raw = self.own_outer_items();
        if fin {
            return self.define_rtn(raw);
        }
        // (a run cut at its text's end has its rest to place, items or
        // none, `crate::cut`)
        if raw.is_empty() && !self.text_cut {
            return Ok(());
        }
        // (a piece whose run ended at a candidate: the resume is its to
        // place)
        if self.cut.is_none() {
            self.define_main_tail(&raw)?;
            return self.fold_apart(raw);
        }
        self.fold_here(raw)
    }

    /// The piece's units: its vertical profile ([`crate::vprof::VPROF`])
    /// and its items ([`PITEMS`]), at its position.
    pub(crate) fn contribute_units(
        &mut self,
        raw: &[ValueId],
        last: Option<u32>,
        reads: ValueId,
        defs: ValueId,
        locals: Vec<ValueId>,
    ) -> R<()> {
        let v = self.v;
        let pid = i64::from_ne_bytes(self.cx.node().raw().to_ne_bytes());
        // (XeTeX's pages are DVI pages, their writer the end node's)
        let dvi = self.ops.xe.get().is_some();
        // (its lines' shape first: the reach of their virtual fonts'
        // characters reads fonts, [`crate::vfreach`])
        let known = std::mem::take(&mut self.line_fonts);
        let mut halt = None;
        let shape = crate::nodes::unit_shape(v, pid, raw, &known, dvi, &mut |l, f| match self
            .vf_reach_list(l, f)
        {
            Ok(x) => x,
            Err(e) => {
                halt.get_or_insert(e);
                ValueId::UNIT
            }
        })
        .unwrap_or(ValueId::UNIT);
        self.line_fonts = known;
        if let Some(e) = halt {
            return Err(e);
        }
        let (ints, marks) = crate::vprof::encode_marks(v, raw);
        crate::vprof::count_unit(&ints);
        // (its vertical profile's unit, the version a page builder folds,
        // in its items' unit too: a finisher placed on another version
        // knows its placement stale, [`Run::finisher_args`])
        let vunit = crate::vprof::unit(v, pid, &ints, marks);
        // (decoded here, beside the other pieces, not on the steps' chain)
        let _ = crate::vprof::decoded(v, vunit);
        self.contribute(crate::vprof::VPROF, v.seq_unit(vunit));
        let it = v.list(vec![
            v.int(pid),
            v.int(last.map_or(-1, i64::from)),
            v.list(raw.to_vec()),
            reads,
            defs,
            v.list(locals),
            // (unused)
            v.int(0),
            // (the items' shape, their lines sealed: what a PDF page's
            // finisher reads, `crate::pages::seal`; none: the items)
            shape,
            vunit,
        ]);
        self.contribute(PITEMS, v.seq_unit(it));
        self.contribute(crate::pages::LINK_ITEMS, it);
        Ok(())
    }

    /// What the piece leaves the next one of the main list
    /// ([`crate::build::MAIN_PD`], [`crate::build::MAIN_SF`],
    /// [`crate::build::MAIN_LAST`]): each defined where its items change
    /// it, from its items alone where they decide it (equal folded onto
    /// the document's start and onto a start no document has), else
    /// folded onto the one value reaching the piece, read: a paragraph's
    /// end is its own, and the pieces read one another's only where an
    /// item leaves the previous standing (spec-redesign §1, exec row).
    pub(crate) fn define_main_tail(&mut self, raw: &[ValueId]) -> R<()> {
        use crate::build::{MAIN_LAST, MAIN_PD, MAIN_SF, MAIN_SINCE, MainTail};
        let v = self.v;
        if raw.is_empty() {
            return Ok(());
        }
        let p = MainTail::probe(v, raw.len());
        let a = MainTail::START.after(v, raw);
        let b = p.after(v, raw);
        // (each field: the items' own value where they decide it;
        // nothing where they leave it as it was, the definition before
        // reaching on; else the value reaching here, read, folded)
        if a.pd == b.pd {
            self.cx
                .define_with(v.field(MAIN_PD), v.int(i64::from(a.pd)), Locality::Global);
        } else if b.pd != p.pd {
            let pd = self
                .eng_read(v.field(MAIN_PD))?
                .map_or(MainTail::START.pd, |x| {
                    i32::try_from(int_of(v, x)).unwrap_or(MainTail::START.pd)
                });
            let t = MainTail {
                pd,
                ..MainTail::START
            }
            .after(v, raw);
            self.cx
                .define_with(v.field(MAIN_PD), v.int(i64::from(t.pd)), Locality::Global);
        }
        if a.sf == b.sf {
            self.cx
                .define_with(v.field(MAIN_SF), v.int(i64::from(a.sf)), Locality::Global);
        } else if b.sf != p.sf {
            let sf = self
                .eng_read(v.field(MAIN_SF))?
                .map_or(1000, |x| i32::try_from(int_of(v, x)).unwrap_or(1000));
            let t = MainTail {
                sf,
                ..MainTail::START
            }
            .after(v, raw);
            self.cx
                .define_with(v.field(MAIN_SF), v.int(i64::from(t.sf)), Locality::Global);
        }
        // (the last item and the contributions since the last candidate
        // apart: a piece that changes one and leaves the other reads
        // nothing of the piece before)
        let last_own = a.last == b.last;
        let since_own = a.since == b.since;
        if last_own {
            self.cx
                .define_with(v.field(MAIN_LAST), a.last_value(), Locality::Global);
        }
        if since_own {
            self.cx
                .define_with(v.field(MAIN_SINCE), a.since_value(v), Locality::Global);
        }
        let last_moves = !last_own && b.last != p.last;
        let since_moves = !since_own && b.since != p.since;
        // (the count moved by the items' own number alone, no candidate
        // among them and nothing before reached into, `\\bigskip` after
        // a paragraph: at least that many, the count before not read,
        // `MainTail::since_at_least`)
        let adds = since_moves && !last_moves && b.since.checked_sub(p.since) == Some(a.since);
        if adds {
            self.cx.define_with(
                v.field(MAIN_SINCE),
                MainTail::since_at_least(v, a.since),
                Locality::Global,
            );
        }
        if last_moves || (since_moves && !adds) {
            let last = self.eng_read(v.field(MAIN_LAST))?;
            let since = self.eng_read(v.field(MAIN_SINCE))?;
            let (last, since, at_least) = MainTail::of_last(v, last, since);
            let t = if at_least {
                // (a deletion reaching back past a count known only as
                // a lower bound: the list itself, a real dependency)
                self.main_tail_full(raw)?
            } else {
                let pd = self
                    .eng_read(v.field(MAIN_PD))?
                    .map_or(MainTail::START.pd, |x| {
                        i32::try_from(int_of(v, x)).unwrap_or(MainTail::START.pd)
                    });
                MainTail {
                    last,
                    since,
                    pd,
                    ..MainTail::START
                }
                .after(v, raw)
            };
            if last_moves {
                self.cx
                    .define_with(v.field(MAIN_LAST), t.last_value(), Locality::Global);
            }
            if since_moves {
                self.cx
                    .define_with(v.field(MAIN_SINCE), t.since_value(v), Locality::Global);
            }
        }
        Ok(())
    }

    /// The candidate the run passed last, when nothing happened after
    /// it: a page finishing there finishes at the piece's end. A group
    /// that closed after it is something (its local definitions, in force
    /// at the candidate, are gone at the end: amsbook's
    /// `\cleardoublepage` is `\clearpage{\pagestyle{empty}...\newpage}`).
    pub(crate) fn last_candidate(&self) -> Option<u32> {
        self.cand_marks.last().and_then(|m| {
            (m.stamp == self.st.stamp()
                && m.sig == self.st.sig()
                && m.gids == self.st.gid_mark()
                && m.nest == self.nest.len()
                && m.contribs == self.contribs.len()
                && m.kids == self.kids.len()
                && m.lines == self.lines_entered)
                .then_some(m.k)
        })
    }

    /// What a finisher needs when a page can finish inside the piece
    /// with commands after it ([`Run::preload_candidate`],
    /// [`Run::give_way`]): per candidate the names the run defined after
    /// it (and its local definitions at any time: a scope closing after
    /// the candidate hides them from a finisher placed after the piece).
    /// The first part is unit. Units otherwise.
    #[allow(clippy::too_many_lines)]
    pub(crate) fn check_data(&mut self, last: Option<u32>) -> (ValueId, ValueId) {
        let v = self.v;
        let n = self.cand_marks.len();
        let inside_possible = !(n == 1 && last == Some(0)) && n > 0;
        if !inside_possible {
            return (ValueId::UNIT, ValueId::UNIT);
        }
        let gids = self.st.gid_mark();
        let mut locals: Vec<(Loc, Field)> = self
            .st
            .defined_local_since(0, gids)
            .into_iter()
            .map(|l| (l, self.loc_field(l)))
            .collect();
        // (by field once for every candidate: a candidate's names are
        // these merged with its own, the first of a field kept)
        locals.sort_unstable_by_key(|x| (x.1.0.raw(), x.0));
        // (every definition of the run, by field once, a standing one
        // first: a candidate's are those made after it, filtered in
        // order, [`State::defined_since_in_order`])
        let mut defs: Vec<RunDef> = self
            .st
            .defined_stamped()
            .into_iter()
            .map(|(l, stamp, local, gid)| {
                (
                    self.loc_field(l),
                    self.st.def_stands(l),
                    l,
                    stamp,
                    local,
                    gid,
                )
            })
            .collect();
        defs.sort_by_key(|x| (x.0.0.raw(), !x.1));
        let marks = self.cand_marks.clone();
        // (a location defined after a candidate with its value there,
        // where the run had it: the page's routine, which runs at the
        // candidate, reads that, [`Run::preload_candidate`]; no value:
        // the routine reads it as it reaches the finisher)
        let at = self.st.at_candidates(v);
        // (each location some candidate holds, by field (then location),
        // with its value where the run ends: a candidate's restored
        // bindings are these filtered, in order)
        let mut held: Vec<(Field, Loc, Option<ValueId>)> = Vec::new();
        for l in at.locs() {
            let f = self.loc_field(l);
            // (a register only stepped, unread: nothing it holds is a value)
            let end = if self.st.is_loaded(l) {
                self.st.id_of(l, v)
            } else {
                None
            };
            held.push((f, l, end));
        }
        held.sort_unstable_by_key(|x| (x.0.0.raw(), x.1));
        // (a candidate's `[value]` lists, one per value: the same value
        // stands at many candidates)
        let kvs: std::cell::RefCell<phitex_defuse::FxHashMap<(Option<ValueId>, i64), ValueId>> =
            std::cell::RefCell::default();
        let kv_list = |x: Option<ValueId>, after: i64| {
            *kvs.borrow_mut()
                .entry((x, after))
                .or_insert_with(|| v.list(std::iter::once(v.int(after)).chain(x).collect()))
        };
        let before = v.str(BEFORE_PIECE);
        let pluses: std::cell::RefCell<phitex_defuse::FxHashMap<(i32, i64), ValueId>> =
            std::cell::RefCell::default();
        // (`[value]` or `[]` (absent) where the run had it; one it had
        // neither read nor defined before is what reached the piece,
        // [`BEFORE_PIECE`], the finisher reads it there; a register it
        // stepped and did not read, that plus the steps, [`before_plus`]:
        // the piece needs no read of it for its page's routine)
        let kv_at = |i: usize, l: Loc| {
            let after = || {
                at.made_after(i, l)
                    .and_then(|j| marks.get(j))
                    .map_or(-1, |m| i64::from(m.k))
            };
            match at.get(i, l) {
                Some(AtVal::Known(x)) => kv_list(x, after()),
                Some(AtVal::Reaching(0)) => before,
                Some(AtVal::Reaching(c)) => {
                    let a = after();
                    *pluses
                        .borrow_mut()
                        .entry((c, a))
                        .or_insert_with(|| super::before_plus(v, c, a))
                }
                None => ValueId::UNIT,
            }
        };
        // (the files written after each candidate)
        let streams: Vec<Vec<Field>> = marks
            .iter()
            .map(|m| self.streams_since(m.contribs))
            .collect();
        let is_last: Vec<bool> = marks.iter().map(|m| Some(m.k) == last).collect();
        // (with whether the run could end there: a finisher of a page
        // firing at a candidate where it could not runs its routine as if
        // there, and the piece's definitions after it stand)
        let cuts: Vec<ValueId> = marks
            .iter()
            .zip(&is_last)
            .map(|(m, &l)| v.int(i64::from(m.cuttable && !l)))
            .collect();
        let src = NameSources {
            n,
            marks: &marks,
            is_last: &is_last,
            locals: &locals,
            defs: &defs,
            held: &held,
            streams: &streams,
            at: &at,
        };
        // (the candidates in the run's order, their stamps, groups and
        // contributions growing: each name's stretches found from where
        // its sources change, not from every candidate's names)
        let monotone = marks.windows(2).all(|w| {
            w[0].stamp <= w[1].stamp && w[0].gids <= w[1].gids && w[0].contribs <= w[1].contribs
        });
        // (how a name standing at the run's end stands: a definition, put
        // back over the routine's (1), or steps of a register the run
        // never read, `b` after candidate `i`, which TeX makes on whatever
        // the routine left there ([`stands_as_steps`]): the finisher adds
        // them to the routine's value and reads nothing)
        let st = &self.st;
        let stand_code = |i: usize, l: Loc, stands: bool| -> i64 {
            if !stands {
                return 0;
            }
            match (st.unread_steps(l), at.get(i, l)) {
                (Some(s), Some(AtVal::Reaching(c))) => stands_as_steps(s.wrapping_sub(c)),
                _ => 1,
            }
        };
        let mut stretches = if monotone {
            src.by_field(&kv_at, &stand_code)
        } else {
            src.by_candidate(&kv_at, &stand_code)
        };
        if crate::exec::obs_flag!("PHITEX_STRETCHES_CHECK") && monotone {
            let mut a = stretches.clone();
            let mut b = src.by_candidate(&kv_at, &stand_code);
            a.sort_unstable_by_key(|x| (x.0.raw(), x.3));
            b.sort_unstable_by_key(|x| (x.0.raw(), x.3));
            assert!(
                a == b,
                "check data stretches differ: {} by field, {} by candidate",
                a.len(),
                b.len()
            );
        }
        // (by field, then by the stretch's first candidate: one list
        // whatever order the run met them in; a package load's by the
        // field's name, one list in whatever store, `crate::pkgmemo`)
        if self.rec_load {
            stretches.sort_by_cached_key(|x| (v.digest(x.0), x.3));
        } else {
            stretches.sort_unstable_by_key(|x| (x.0.raw(), x.3));
        }
        // (one list of the stretches in a row, five values each: no list
        // made per stretch)
        // (and the stretches without their values, five values each, the
        // value's kind in its place, [`names_index_at`]: a finisher reads
        // which names stand at its candidate through this, and a name's
        // value only where it uses it, [`Run::fin_lazy_value`])
        let n = |x: usize| v.int(i64::try_from(x).unwrap_or(i64::MAX));
        let mut index = Vec::with_capacity(stretches.len() * 5);
        for &(f, g, kv, lo, hi) in &stretches {
            index.extend([f, v.int(g), v.int(kv_kind(v, kv)), n(lo), n(hi)]);
        }
        let stretches = stretches
            .into_iter()
            .flat_map(|(f, g, kv, lo, hi)| [f, v.int(g), kv, n(lo), n(hi)])
            .collect();
        (
            ValueId::UNIT,
            v.list(vec![v.list(stretches), v.list(cuts), v.list(index)]),
        )
    }

    /// A piece's end when no page needs finding in its own run: its
    /// insertion class markers given the registers where it ends, its
    /// units. Its page parameter markers stay `[tag]`: the page builder
    /// reads the parameters reaching it where it is ([`Run::page_params_at`]),
    /// so a piece reads none (an output routine setting `\vsize` would
    /// refute every piece after it).
    pub(crate) fn fold_apart(&mut self, mut raw: Vec<ValueId>) -> R<()> {
        let last = self.last_candidate();
        // (what its commands read, before the reads that resolve its
        // markers: those are no command's)
        let (reads, defs) = self.check_data(last);
        // (its insertion class markers that are not its own stay `[tag,
        // n]`: read where the piece is by the step that folds it,
        // [`Run::resolve_params_of`], as its page parameters are; a
        // piece with a footnote does not wait for the routine before it
        // that empties the class's box)
        self.pin_reaching_page_params(&mut raw)?;
        self.contribute_units(&raw, last, reads, defs, Vec::new())?;
        Ok(())
    }

    /// A piece whose run ended at a candidate ([`Run::finish_candidate`]):
    /// it gives its items up to the candidate as its units (the page is
    /// the page builder's to find, as for any piece) and places the
    /// resume piece after it, which runs the rest from the continuation,
    /// a field the piece defines ([`Run::cont_encode`], [`cont_field`]). Nothing here reads the page:
    /// where the cut is is the piece's text's alone. A stop here stops
    /// the run: the end is a command of its own ([`Run::begin_command`]).
    pub(crate) fn fold_here(&mut self, raw: Vec<ValueId>) -> R<()> {
        let t0 = std::time::Instant::now();
        let r = self.fold_here_(raw);
        phitex_pdf::phase::add(18, t0);
        r
    }

    pub(crate) fn fold_here_(&mut self, mut raw: Vec<ValueId>) -> R<()> {
        let v = self.v;
        let peeked = self.leave_peeked()?;
        // (its input read up to the candidate: the siblings it takes are
        // known, and so are the fields it defines)
        let n = self.claim_count();
        if n != 0 {
            self.cx.claim(n);
        }
        let mut defs = self.def_fields();
        defs.extend(PAGE_FIELDS.map(|f| v.field(f)));
        self.cx.narrow(MayDefine::Names(defs));
        self.begin_command();
        self.define_main_tail(&raw)?;
        let Some(k) = self.cut else { return Ok(()) };
        if crate::exec::obs_flag!("PHITEX_TEX_TRACE") {
            eprintln!("  cut {}: at candidate {k}", self.cx.node().raw());
        }
        // (what a page firing at an earlier candidate reads there: the
        // names the run defined after it, its locals at the cut being
        // later than it, `Run::preload_candidate`; a cut at the text's
        // end is at no candidate: the last one the run passed is its last
        // if nothing happened after it, as at any piece's end)
        let last = if self.text_cut {
            self.last_candidate()
        } else {
            Some(k)
        };
        let (reads, defs) = self.check_data(last);
        self.pin_reaching_page_params(&mut raw)?;
        self.cut_files();
        let (mut cont, locals) = self.cont_encode()?;
        if let Some(x) = peeked {
            let mut xs = list_of(v, cont);
            xs.push(x);
            cont = v.list(xs);
        }
        if crate::exec::obs_flag!("PHITEX_CONT_DUMP") {
            let xs = list_of(v, cont);
            for (i, &x) in xs.iter().enumerate() {
                let parts = list_of(v, x);
                eprintln!(
                    "contdump: node {} k {k} part {i} digest {:016x} len {}: {}",
                    self.cx.node().raw(),
                    crate::val::digest(v, x),
                    parts.len(),
                    v.render(x).chars().take(300).collect::<String>()
                );
                for (j, &y) in parts.iter().enumerate() {
                    eprintln!(
                        "contdump:   {i}.{j} {:016x} {}",
                        crate::val::digest(v, y),
                        v.render(y).chars().take(200).collect::<String>()
                    );
                    // (the state's slots, saves and definitions one by one)
                    if i == 4 && j < 3 {
                        for (m, &z) in list_of(v, y).iter().enumerate() {
                            eprintln!(
                                "contdump:     {i}.{j}.{m} {:016x} {}",
                                crate::val::digest(v, z),
                                v.render(z).chars().take(300).collect::<String>()
                            );
                        }
                    }
                }
            }
        }
        // (a text cut with no item for the main list: no units, as a
        // piece with none has)
        if !raw.is_empty() {
            self.contribute_units(&raw, last, reads, defs, locals)?;
        }
        let flags = i64::from(self.top) | (i64::from(self.doc) << 1);
        let pid = v.int(i64::from_ne_bytes(self.cx.node().raw().to_ne_bytes()));
        // (the siblings the rest of the piece will take where the piece's
        // text says so: what it takes less what it took before the cut;
        // the nodes after the resume run on that instead of waiting for
        // the resume's run, and a run that takes others restructures
        // them; unknown, -1: decided by the resume's run)
        let rest = self
            .claim_guess()
            .map_or(-1, |k| i64::try_from(k.saturating_sub(n)).unwrap_or(-1));
        // (the rest of the piece after it, its continuation its arguments:
        // the finisher of a page firing at the cut, or at a candidate of
        // the piece before it, the page builder places right after the
        // piece, so before the rest, which reads what their routines
        // leave; a `\write18`'s tool node the run ended at right before
        // it, `Run::tool_command`)
        // (the continuation and the guess are a field the piece defines,
        // `cont:<piece>:<k>`, read by the rest at its start: the rest is
        // the piece's and the candidate's, a change of the piece's state
        // at the cut a definition that changed, which reruns the rest in
        // place, docs/spec-continuations.md §2.2)
        // (the rest is the piece's, whichever candidate it is cut at,
        // [`CUT_K`]: a cut that moves to another candidate, a page firing
        // a line earlier inside a paragraph, changes the continuation and
        // reruns the same rest in place. Keyed by the candidate, the rest
        // was made anew, and so was every rest after it, one link per
        // commit, each one for a moment the definition every reader after
        // it met: lineno's second pass at -j1, whose routine fires at every
        // line, never ended (a finisher re-asked 17 times by one field,
        // the rests' page chain folded again for each), and thumbs'
        // overview loop at -j4 and -j8 now and then ran on for ever)
        // (observe, `PHITEX_CONT_TRACE=<piece>`: the continuation a piece
        // hands its rest, to find what in it moves with an edit)
        if crate::exec::obs_str!("PHITEX_CONT_TRACE")
            .is_some_and(|w| w == int_of(v, pid).to_string())
        {
            eprintln!("cont-trace: {} {}", int_of(v, pid), v.render(cont));
        }
        self.cx.define_with(
            cont_field(v, pid, CUT_K),
            v.list(vec![cont, v.int(rest)]),
            Locality::Global,
        );
        if let Some(t) = self.tool_cut {
            self.cx.follow(self.ops.toolnode, list_of(v, t));
        }
        let i = self.cx.follow(
            self.ops.resume,
            vec![v.int(flags), pid, v.int(i64::from(CUT_K))],
        );
        // (its brackets until it runs, from its continuation's scope
        // shape as a piece's are from its text: a close the piece's text
        // predicted that the cut moves into the rest is filed there in
        // this commit, so the readers after the rest keep their depth.
        // Left to the rest's run, each such cut filed the piece's close
        // away and the rest's run filed it back, two walks of every
        // reader after them and the runs between woken on a scope left
        // open: 268 of the 956 bracket changes at commit in the beamer
        // user guide's -j4 build, mc 80293.)
        let e = crate::ops::predicted_effect(self.ops, v, &[cont], true);
        self.cx.predict_placed_effect(i, e);
        Ok(())
    }

    /// A finisher whose page fired at a candidate inside its piece (one
    /// the piece could not end at, a group or conditional of its own
    /// open there): the routine ran on the piece's state at the
    /// candidate ([`Run::preload_candidate`]); the piece's definitions
    /// after the candidate that stand at its end are later in TeX's order
    /// than the routine's, so where the routine defined one of them
    /// globally, the piece's stands (the value reaching here, put back).
    /// (Arguments past the fourth: the rest of the piece's items, the
    /// piece's node, the candidate, unused, what it defined after the
    /// candidate.)
    pub(crate) fn give_way(&mut self, args: &[ValueId]) -> R<()> {
        let v = self.v;
        if !self.fin.as_ref().and_then(|c| c.brk).is_some_and(|b| b.2) {
            return Ok(());
        }
        let a = |i: usize| args.get(i).copied().unwrap_or(ValueId::UNIT);
        if args.len() < 9 || a(5) == ValueId::UNIT {
            return Ok(());
        }
        let gdefs: Vec<ValueId> = self
            .publication()
            .into_iter()
            .filter(|d| d.2 == Locality::Global)
            .map(|d| d.0.0)
            .collect();
        let mut restore = Vec::new();
        for e in list_of(v, a(8)) {
            let xs = list_of(v, e);
            let Some(&f) = xs.first() else { continue };
            let code = xs.get(1).map_or(0, |&g| int_of(v, g));
            if code != 0 && gdefs.contains(&f) {
                restore.push((Field(f), steps_standing(code)));
            }
        }
        let at = self.fin_page().map(|p| p.at);
        for (f, steps) in restore {
            let loc = self.loc_of(f);
            if let Some(at) = at {
                let left = self.st.id_of(loc, v);
                self.cx.define_with(
                    super::fire_left_field(v, at, f),
                    v.list(left.into_iter().collect()),
                    Locality::Global,
                );
            }
            // (steps of a register the piece never read: TeX makes them on
            // what the routine left, so they go on the routine's value, as
            // a step of its own where it only stepped the register too; the
            // value reaching here is the piece's steps on what reached the
            // piece, without the routine's, and reading it made every such
            // finisher a reader of `\g__mark_int` (amsldoc at -j8))
            if let Some(b) = steps {
                if b != 0 && !self.st.add(v, loc, b, true) {
                    let x = self.int_loc(loc)?;
                    self.set_loc(loc, crate::state::Entry::int(x.wrapping_add(b)), true);
                }
                continue;
            }
            let x = self.eng_read(f)?;
            self.set_loc(loc, crate::state::Entry::raw(x), true);
        }
        Ok(())
    }
}

// ------------------------------------------------------ continuations

/// A line of the input left, as a text segment of a node's arguments
/// (`decode_seg`): the characters from its position on, its state, and
/// whether its end is still due.
pub(crate) fn line_frame(v: &Values, s: &Line) -> Option<ValueId> {
    let end_due = s.ends && s.endch < -1;
    if s.loc >= s.buf.len() && !end_due {
        return None;
    }
    let chars = || {
        s.buf[s.loc.min(s.buf.len())..]
            .iter()
            .map(|&c| char::from_u32(c).unwrap_or('?'))
    };
    let starts = s.starts && s.endch == -2;
    let mut xs = vec![
        v.str("s"),
        ValueId::UNIT,
        v.int(i64::from(s.state)),
        v.int(-2),
        v.int(
            i64::from(starts)
                | (i64::from(end_due) << 1)
                | (i64::from(s.rescanned) << 2)
                | (i64::from(s.chars) << 3),
        ),
    ];
    if let Some((name, at, unit)) = s.origin {
        let at = at + s.loc.min(s.buf.len());
        xs.push(name);
        xs.push(v.int(i64::try_from(at).unwrap_or(0)));
        if s.lineno > 0 || unit != ValueId::UNIT || s.owner.is_some() {
            xs.push(v.int(i64::from(s.lineno)));
        }
        // (a unit's line: its place from the unit's start, the unit named)
        if unit != ValueId::UNIT || s.owner.is_some() {
            xs.push(unit);
        }
        // (a document piece's line: the node whose text it is, and its
        // line there, `Line::owner`)
        if let Some((n, k)) = s.owner {
            xs.push(v.int(i64::from_ne_bytes(n.to_ne_bytes())));
            xs.push(v.int(i64::from(k)));
        }
    }
    // (the frame the line was decoded from, where the line is still
    // what it gave: that value again, no copy of the text; the values
    // are interned, so it is the value a copy would make. A resume's
    // rest is its predecessor's rest less what it read: a copy of it at
    // every cut was the square of a long slice's length)
    if s.loc == 0
        && let Some(f) = s.src
        && v.with_list(f, |fs| {
            fs.len() == xs.len()
                && fs[0] == xs[0]
                && fs[2..] == xs[2..]
                && v.with_str(fs[1], |t| t.chars().eq(chars())) == Some(true)
        }) == Some(true)
    {
        return Some(f);
    }
    xs[1] = v.str(&chars().collect::<String>());
    Some(v.list(xs))
}

pub(crate) fn file_frames(v: &Values, f: &crate::run::FileRest) -> Vec<ValueId> {
    // (a file read as units, not read yet: the file as its units, a lazy
    // file again where the frames are decoded, `crate::run::units_frame`)
    if let Some(u) = crate::run::units_frame(v, f) {
        return vec![u];
    }
    // (a cut's rest: its lines a field, [`Run::cut_files`]; none left, none)
    if f.win.is_some() {
        return f
            .rest_frame(v)
            .filter(|_| f.has_lines())
            .into_iter()
            .collect();
    }
    vec![v.list(vec![
        v.str("f"),
        f.id,
        v.int(i64::try_from(f.off).unwrap_or(0)),
        f.name,
    ])]
}

pub(crate) fn opt_val(x: Option<ValueId>) -> ValueId {
    x.unwrap_or(ValueId::UNIT)
}

pub(crate) fn gid_int(v: &Values, g: Option<u32>) -> ValueId {
    v.int(g.map_or(-1, i64::from))
}

pub(crate) fn int_gid(k: i64) -> Option<u32> {
    (k >= 0).then(|| u32::try_from(k).unwrap_or(0))
}

impl Run<'_, '_> {
    /// The run stopped at a candidate, as a value for the resume piece:
    /// the input left (the token levels' rests, top first, then the text
    /// not reached), the levels of the nest with their lists, the
    /// conditionals open, the state table's groups (their local bindings
    /// and saves), the base-level values of the locations those bindings
    /// hide (the resume checks them against the engine's: a global
    /// definition in between stands, §283), and the rest of the run's
    /// counters. Also the group-local bindings themselves, for the
    /// finisher.
    pub(crate) fn cont_encode(&mut self) -> R<(ValueId, Vec<ValueId>)> {
        self.cont_encode_as(false)
    }

    /// [`Run::cont_encode`]; `closed`: at the close of the engine scope
    /// the run ran in, a level of its own open ([`Run::closed_scope`]):
    /// no state table (the run's bindings were the closed scope's,
    /// unsaved there, §282; the rest reads what stands outside it from
    /// the engine, the run's global definitions among it), its levels
    /// with no saves or definitions below them.
    #[allow(clippy::too_many_lines)]
    pub(crate) fn cont_encode_as(&mut self, closed: bool) -> R<(ValueId, Vec<ValueId>)> {
        self.cont_encode_with(closed, true)
    }

    /// [`Run::cont_encode_as`]; `frames` false: no input (a checkpoint's,
    /// whose input is the node's text from its place, `crate::resume`:
    /// the rest encoded at every checkpoint would cost the text's length
    /// at each).
    #[allow(clippy::too_many_lines)]
    pub(crate) fn cont_encode_with(
        &mut self,
        closed: bool,
        with_frames: bool,
    ) -> R<(ValueId, Vec<ValueId>)> {
        let v = self.v;
        // (each token level's file line: of the innermost file read
        // below it, §304, a file it is inside staying open until the
        // level is read to its end; below them all, the text's)
        let here_of = |c: Option<crate::run::FileLine>| -> Vec<ValueId> {
            match c {
                Some(crate::run::FileLine::Known(n)) => vec![ValueId::UNIT, v.int(n)],
                Some(crate::run::FileLine::Piece(name, own)) => {
                    crate::run::piece_here(v, name, own)
                }
                None => Vec::new(),
            }
        };
        let base = self.text_line();
        let mut cur = base;
        let mut level_here = Vec::with_capacity(self.input.levels.len());
        for l in &self.input.levels {
            match l.kind {
                crate::input::kind::TOKS => {}
                crate::input::kind::LINE => {
                    if let Some(c) = crate::run::line_of(self.input.line(*l)) {
                        cur = Some(c);
                    }
                }
                _ => {
                    cur = Some(crate::run::FileLine::Known(i64::from(
                        self.input.file(*l).line,
                    )));
                }
            }
            level_here.push(here_of(cur));
        }
        // (and what the level was, where TeX shows it in an error's
        // context: tokens put back or inserted, a macro's by its name,
        // `crate::input::Lv`, read by `crate::run::frame_level`)
        let toks_frame = |toks: &[crate::val::Tok], here: &[ValueId], lv: crate::input::Lv| {
            let mut t = vec![v.str("t"), toks_value(v, toks)];
            t.extend(here.iter().copied());
            t.extend(crate::run::lv_value(v, lv));
            v.list(t)
        };
        let lv_of = crate::input::Lv::of_level;
        let base_here = here_of(base);
        let mut frames = Vec::new();
        let levels: &[crate::input::Level] = if with_frames { &self.input.levels } else { &[] };
        for (i, l) in levels.iter().enumerate().rev() {
            match l.kind {
                crate::input::kind::TOKS => {
                    let r = self.input.arena.get(l.rest());
                    if !r.is_empty() {
                        frames.push(toks_frame(r, &level_here[i], lv_of(l)));
                    }
                }
                crate::input::kind::LINE => {
                    if let Some(f) = line_frame(v, self.input.line(*l)) {
                        frames.push(f);
                    }
                }
                _ => frames.extend(file_frames(v, self.input.file(*l))),
            }
        }
        // (a format's text read from chunks: named by the chunk and line
        // it goes on at, never by its text, `crate::chunks`)
        let chunk_rest = if with_frames {
            crate::chunks::chunk_at(self.input.text_rest())
        } else {
            None
        };
        let mut chunked = false;
        for s in if with_frames {
            self.input.text_rest()
        } else {
            &[]
        } {
            if crate::chunks::from_chunk(s) {
                if !chunked && let Some((id, k)) = chunk_rest {
                    frames.push(crate::chunks::frame(v, id, k));
                }
                chunked = true;
                continue;
            }
            match s {
                Seg::Chunk(..) => {}
                Seg::Line(l) => {
                    if let Some(f) = line_frame(v, l) {
                        frames.push(f);
                    }
                }
                Seg::Toks(t, lv) => {
                    if !t.is_empty() {
                        frames.push(toks_frame(t, &base_here, *lv));
                    }
                }
                Seg::File(f) => frames.extend(file_frames(v, f)),
            }
        }
        // the state table's groups
        let open: Vec<u32> = self
            .nest
            .iter()
            .filter(|l| l.group != 0)
            .map(|l| l.gid)
            .collect();
        if let Some(name) = crate::exec::obs_str!("PHITEX_CONT_SHOW") {
            let l = self.loc_of(v.field(name));
            eprintln!(
                "cont {} at a cut: {name}: {} (open groups {open:?})",
                self.cx.node().raw(),
                self.st.debug_marks(l)
            );
        }
        self.flush_bulk_codes();
        let mut c = self.st.cont(v, &open);
        // (a checkpoint's table is its base table, the save stack with
        // it, `State::base_of`: none here, and its stamps and groups as
        // they are, as the base table holds them)
        let raw = !with_frames;
        if closed || raw {
            c.slots.clear();
            c.save.clear();
            c.defined.clear();
        }
        // (the stamps and the group numbers the continuation carries, by
        // their order only: a resume compares them with each other and
        // with its own, all later; what a run made before them, or how
        // many groups it opened and closed, does not change it)
        let mut stamps: Vec<u64> = vec![c.stamp];
        let mut gids: Vec<u32> = vec![c.next_gid];
        for l in &self.nest {
            stamps.push(l.open_stamp);
            gids.push(l.gid);
        }
        for x in &c.slots {
            stamps.extend([x.save_stamp, x.ginert]);
            gids.push(x.save_gid);
            if let Some((st, _, g)) = x.ldef {
                stamps.push(st);
                gids.extend(g);
            }
        }
        for x in &c.save {
            stamps.extend([x.stamp, x.at, x.ldef.0]);
            gids.push(x.gid);
            gids.extend(x.ldef.2);
        }
        stamps.sort_unstable();
        stamps.dedup();
        gids.sort_unstable();
        gids.dedup();
        // (0 stays 0: no stamp, no group)
        let st_of = |x: u64| -> u64 {
            if raw {
                x
            } else if x == 0 {
                0
            } else {
                u64::try_from(stamps.partition_point(|&y| y < x)).unwrap_or(0)
                    + u64::from(stamps[0] != 0)
            }
        };
        let gid_of = |x: u32| -> u32 {
            if raw {
                x
            } else if x == 0 {
                0
            } else {
                u32::try_from(gids.partition_point(|&y| y < x)).unwrap_or(0)
                    + u32::from(gids[0] != 0)
            }
        };
        let nest: Vec<ValueId> = self
            .nest
            .iter()
            .map(|l| {
                let (lang, packed) = l.par.map_or((ValueId::UNIT, ValueId::UNIT), |(a, b)| {
                    (v.int(a), v.int(b))
                });
                v.list(vec![
                    v.int(i64::from(l.mode)),
                    v.int(l.group),
                    v.int(l.lid),
                    v.int(i64::from(l.owns)),
                    v.list(l.list.iter().map(|x| x.to_value(v)).collect()),
                    v.int(i64::from(l.fold.sf)),
                    v.int(i64::from(l.fold.pd)),
                    v.int(i64::try_from(l.fold.since_bp).unwrap_or(0)),
                    lang,
                    packed,
                    v.int(l.prev_graf),
                    v.list(l.extra.clone()),
                    v.int(i64::from(if closed { 0 } else { gid_of(l.gid) })),
                    v.int(if closed {
                        0
                    } else {
                        i64::try_from(l.save_base).unwrap_or(0)
                    }),
                    v.int(if closed {
                        0
                    } else {
                        i64::try_from(l.def_base).unwrap_or(0)
                    }),
                    v.int(if closed {
                        0
                    } else {
                        i64::from_ne_bytes(st_of(l.open_stamp).to_ne_bytes())
                    }),
                    toks_value(v, &l.ag),
                    v.int(l.clang),
                    // (the line and place the level began at, for the
                    // reports that name them, §816: a cut inside a
                    // paragraph, `crate::cut`)
                    crate::cut::line_mark_value(v, l.mode_line),
                    crate::cut::place_value(v, l.mode_place.as_ref()),
                ])
            })
            .collect();
        let conds = v.list(self.conds.iter().map(|&c| v.int(i64::from(c))).collect());
        let codes = v.list(self.if_codes.iter().map(|&c| v.int(i64::from(c))).collect());
        if let Some(name) = crate::exec::obs_str!("PHITEX_CONT_SHOW") {
            let l = self.loc_of(v.field(name));
            let hit = c.slots.iter().find(|s| s.loc == l);
            eprintln!(
                "cont {} encodes {name}: {:?}",
                self.cx.node().raw(),
                hit.map(|s| (
                    s.cur.map(|x| v.render(x)),
                    s.loaded,
                    s.save_gid,
                    s.ldef,
                    s.group_local
                ))
            );
        }
        let mut slots = Vec::new();
        let mut overrides = Vec::new();
        let mut locals = Vec::new();
        for s in &c.slots {
            let f = self.loc_field(s.loc);
            if s.group_local {
                let after = v.int(self.made_after(s.ldef.map(|d| d.0)));
                // (the value outside the groups, for the rest to tell
                // whether one was defined since: this run's own; one that
                // reaches it only passes through, not looked at, and the
                // rest asks whether the same definition reaches it
                // (`Run::cont_state`). Read here, `\begin`'s line of the
                // environment around (LaTeX's `\@currenvline`) moved with
                // each line inserted above, and every piece cut inside
                // another environment in it ran again, and its rest:
                // circuitikz's manual, a paragraph added, 1.9 s of which
                // 1.4 for that. A package load's run is kept for other
                // builds, whose definers are others: read)
                let base = match s.base {
                    Some(x) => Some(x),
                    None if self.rec_load => Some(self.eng_read(f)?),
                    None => None,
                };
                overrides.push(v.list(match base {
                    Some(x) => vec![f.0, opt_val(x), after],
                    None => vec![f.0, ValueId::UNIT, after, v.int(1)],
                }));
                locals.push(v.list(vec![f.0, opt_val(s.cur), after]));
            }
            let (stamp, local, gid) = s.ldef.map_or((-1, 0, None), |(st, l, g)| {
                (
                    i64::from_ne_bytes(st_of(st).to_ne_bytes()),
                    i64::from(l),
                    g.map(gid_of),
                )
            });
            // (a binding the resume does not keep, `loaded` false, is
            // read from the engine there: its value is no part of the
            // continuation. Carried, a global definition the run made in
            // a group it opened, a `\newlabel` read from the `.aux` in
            // `\begin{document}`'s, changed the continuation, and the
            // rest of `\begin{document}` ran again for one label: Grail's
            // heading edit, 144 ms)
            slots.push(v.list(vec![
                f.0,
                if s.loaded {
                    opt_val(s.cur)
                } else {
                    ValueId::UNIT
                },
                v.int(i64::from(s.loaded)),
                v.int(i64::from(gid_of(s.save_gid))),
                v.int(i64::from_ne_bytes(st_of(s.save_stamp).to_ne_bytes())),
                v.int(i64::from_ne_bytes(st_of(s.ginert).to_ne_bytes())),
                v.int(stamp),
                v.int(local),
                gid_int(v, gid),
            ]));
        }
        let mut saves = Vec::new();
        for s in &c.save {
            let f = self.loc_field(s.loc);
            saves.push(v.list(vec![
                f.0,
                if s.prev_loaded {
                    opt_val(s.prev)
                } else {
                    ValueId::UNIT
                },
                v.int(i64::from(s.prev_loaded)),
                v.int(i64::from(gid_of(s.gid))),
                v.int(i64::from_ne_bytes(st_of(s.stamp).to_ne_bytes())),
                v.int(i64::from_ne_bytes(st_of(s.at).to_ne_bytes())),
                v.int(i64::from_ne_bytes(st_of(s.ldef.0).to_ne_bytes())),
                v.int(i64::from(s.ldef.1)),
                gid_int(v, s.ldef.2.map(gid_of)),
            ]));
        }
        let mut defined = Vec::new();
        for &l in &c.defined {
            defined.push(self.loc_field(l).0);
        }
        let state = v.list(vec![
            v.list(slots),
            v.list(saves),
            v.list(defined),
            v.int(i64::from_ne_bytes(st_of(c.stamp).to_ne_bytes())),
            v.int(i64::from(gid_of(c.next_gid))),
        ]);
        // (the next list id: the rest's lists must not take the ids of the
        // open lists it carries, and that is all it needs; the run's own
        // count of the lists it made, closed ones among them, would make
        // the continuation of a run that set one more box before the cut
        // another, and run the rest again for nothing: a checkpoint, the
        // run's own state, keeps it)
        let next_lid = if raw {
            self.next_lid
        } else {
            self.nest
                .iter()
                .map(|l| l.lid)
                .filter(|&l| !crate::boxscope::is_global(l))
                .fold(0, i64::min)
        };
        let misc = v.list(vec![
            v.int(next_lid),
            v.int(self.last_par.0),
            v.int(self.last_par.1),
            // (the lines the run began, in all files: counts a run
            // compares only with themselves (its watchdog's progress, a
            // candidate's mark, `Run::same_first_token`), not carried: a
            // file read before the cut one line longer, the `.aux` with a
            // `\citation` more, would change the continuation for
            // nothing, and the rest of `\begin{document}` ran again)
            v.int(0),
            v.int(0),
            v.int(i64::from(self.rd.eof)),
            v.int(i64::from(self.rd.radix)),
            v.int(self.rd.cur_order as i64),
            // (the read-time commands' count: a resume keys its own by its
            // node, from its start, as the read-time objects' counts)
            v.int(0),
            // (the run's mutation count is compared only with itself
            // within one command, `Run::rewind`: not carried, an edit
            // before the cut would change the continuation for nothing)
            v.int(0),
            v.int(i64::from(self.read_back_done)),
            v.int(i64::from(self.rd.astate.is_some())),
            v.int(self.rd.astate.unwrap_or(0)),
            v.int(self.rd.aopen),
            v.int(i64::from(self.rd.claim_rest)),
            v.int(i64::from(self.hint_void)),
            v.int(i64::from(self.rd.no_pull)),
            v.int(i64::from(self.rec_load)),
            v.int(i64::from(self.cond_loaded || self.cond_stop)),
            // (XeTeX's classes of the last character and of a space: a
            // cut inside a paragraph, `crate::cut`)
            v.int(i64::from(self.rd.ic_prev)),
            v.int(i64::from(self.rd.ic_space)),
            // (a page parameter changed since the last candidate, its
            // marker not made: the rest makes it, `State::pp_dirty`; the
            // cut is at that candidate, so the run's own marker, made at
            // its end, is after it, in what the rest goes on with)
            v.int(i64::from(self.st.page_params_changed())),
        ]);
        let cont = v.list(vec![
            v.list(frames),
            v.list(nest),
            conds,
            codes,
            state,
            misc,
            v.list(overrides),
        ]);
        if crate::exec::obs_flag!("PHITEX_CONT_PARTS") {
            let xs = list_of(v, cont);
            let st = list_of(v, xs[4]);
            eprintln!(
                "cont-parts {} k {}: {:?} state {:?} misc {:?}",
                self.cx.node().raw(),
                self.cand,
                xs.iter().map(|x| x.raw() % 100_000).collect::<Vec<_>>(),
                st.iter().map(|x| x.raw() % 100_000).collect::<Vec<_>>(),
                list_of(v, xs[5])
                    .iter()
                    .map(|&x| int_of(v, x))
                    .collect::<Vec<_>>()
            );
        }
        Ok((cont, locals))
    }

    /// The continuation `x`'s text as the run's input, from its start,
    /// with each segment's file line (a resume's start, before
    /// [`Run::cont_state`]).
    pub(crate) fn cont_text(&mut self, x: ValueId) -> R<()> {
        let v = self.v;
        let xs = list_of(v, x);
        let frames = self.resolve_units(&[xs.first().copied().unwrap_or(ValueId::UNIT)])?;
        self.input.text = crate::run::decode_segs(v, &frames);
        // (where each segment was read: a token frame's file line)
        self.cont_lines = frames
            .first()
            .map(|&l| list_of(v, l))
            .unwrap_or_default()
            .iter()
            .filter(|&&f| crate::run::first_seg(v, &[v.list(vec![f])]).is_some())
            .map(|&f| crate::run::frame_line(v, f))
            .collect();
        self.input.text_at = 0;
        Ok(())
    }

    /// A resume piece's start past its text ([`Run::cont_text`]): the
    /// state, the nest, the conditionals and the rest the continuation
    /// carries ([`Run::cont_encode`]); the base-level values the open
    /// groups' bindings hide checked against the engine's reaching here
    /// (a global definition between the cut and here, the finisher's,
    /// replaces the binding and makes the groups' saves inert, §283).
    #[allow(clippy::too_many_lines)]
    pub(crate) fn cont_state(&mut self, x: ValueId, pid: ValueId) -> R<()> {
        let v = self.v;
        let xs = list_of(v, x);
        let a = |i: usize| xs.get(i).copied().unwrap_or(ValueId::UNIT);
        // the state table first: the levels index its saves
        let st = list_of(v, a(4));
        let sa = |i: usize| st.get(i).copied().unwrap_or(ValueId::UNIT);
        let u = |x: ValueId| u64::from_ne_bytes(int_of(v, x).to_ne_bytes());
        let mut slots = Vec::new();
        for e in list_of(v, sa(0)) {
            let ys = list_of(v, e);
            if ys.len() < 9 {
                continue;
            }
            let loc = self.loc_of(Field(ys[0]));
            let stamp = int_of(v, ys[6]);
            slots.push(ContSlot {
                loc,
                cur: some(ys[1]),
                loaded: int_of(v, ys[2]) != 0,
                save_gid: u32::try_from(int_of(v, ys[3])).unwrap_or(0),
                save_stamp: u(ys[4]),
                ginert: u(ys[5]),
                ldef: (stamp >= 0).then(|| {
                    (
                        u64::from_ne_bytes(stamp.to_ne_bytes()),
                        int_of(v, ys[7]) != 0,
                        int_gid(int_of(v, ys[8])),
                    )
                }),
                base: None,
                group_local: false,
            });
        }
        let mut save = Vec::new();
        for e in list_of(v, sa(1)) {
            let ys = list_of(v, e);
            if ys.len() < 6 {
                continue;
            }
            let loc = self.loc_of(Field(ys[0]));
            save.push(ContSaved {
                loc,
                prev: some(ys[1]),
                prev_loaded: int_of(v, ys[2]) != 0,
                gid: u32::try_from(int_of(v, ys[3])).unwrap_or(0),
                stamp: u(ys[4]),
                at: u(ys[5]),
                ldef: if ys.len() >= 9 {
                    (u(ys[6]), int_of(v, ys[7]) != 0, int_gid(int_of(v, ys[8])))
                } else {
                    (0, false, None)
                },
            });
        }
        let mut defined = Vec::new();
        for f in list_of(v, sa(2)) {
            defined.push(self.loc_of(Field(f)));
        }
        // (the locations above were computed in the run's first state:
        // a field past the static cells has its location there, kept)
        let mut ns = State::from_cont(
            v,
            ContState {
                slots,
                save,
                defined,
                stamp: u(sa(3)),
                next_gid: u32::try_from(int_of(v, sa(4))).unwrap_or(0),
            },
        );
        ns.adopt_spill(&self.st);
        self.st = ns;
        if let Some(name) = crate::exec::obs_str!("PHITEX_CONT_SHOW") {
            let l = self.loc_of(v.field(name));
            eprintln!(
                "cont {} loaded: {name}: {}",
                self.cx.node().raw(),
                self.st.debug_marks(l)
            );
        }
        // the fields the finishers between the cut and this resume
        // defined globally (`gdefs`, the window after the cutting node),
        // read only where a group's binding is open at the cut: they
        // decide nothing else here, and a finisher placed between would
        // run this resume again for nothing
        let hidden = list_of(v, a(6));
        let gdefs: Vec<GDef> = match Some(pid).filter(|&p| p != ValueId::UNIT) {
            Some(p) if self.cx.op() == self.ops.resume && !hidden.is_empty() => {
                self.gdefs_after(int_of(v, p))?
            }
            _ => Vec::new(),
        };
        let piece = int_of(v, pid);
        for e in hidden {
            let ys = list_of(v, e);
            if ys.len() < 2 {
                continue;
            }
            let f = Field(ys[0]);
            let after = ys.get(2).map_or(-1, |&c| int_of(v, c));
            // (what reached the piece, which did not look at it
            // (`Run::cont_encode_with`): where the same definition
            // reaches here none was made since, whatever it is)
            let (x0, x1) = if ys.len() > 3 {
                let from = phitex_defuse::NodeId::from_raw(u64::from_ne_bytes(piece.to_ne_bytes()));
                let was = self.cx.def_site_at(f, phitex_defuse::At::Before(from))?;
                if was == Some(self.cx.def_site(f)?) && !replaced(&gdefs, f, piece, after) {
                    continue;
                }
                let x0 = match self.field_at(f, from, true)? {
                    phitex_defuse::FieldAt::Def(x, _) => Some(x),
                    _ => None,
                };
                (x0, self.eng_read(f)?)
            } else {
                (some(ys[1]), self.eng_read(f)?)
            };
            // (§279: a global definition replaces the group's local value
            // whatever it defines, the value outside the group too: by
            // the definition, not the value; a routine's at a candidate
            // the binding was made after left it standing)
            if replaced(&gdefs, f, piece, after) {
                let loc = self.loc_of(f);
                if super::box_reg_of(v, f).is_some()
                    && let Some(x) = x1
                {
                    if crate::exec::obs_flag!("PHITEX_FIRE_TRACE") {
                        eprintln!(
                            "fire-box: rest {} takes {}",
                            self.cx.node().raw(),
                            crate::val::field_name(v, f)
                        );
                    }
                    // (a routine's `\box`, §1079: the binding replaced at
                    // its level, which the groups keep or restore as TeX's)
                    self.st
                        .modify(loc, crate::state::Entry::raw(Some(x)), false, false);
                    continue;
                }
                self.st.override_global(loc, x1);
                continue;
            }
            if crate::exec::obs_flag!("PHITEX_PAGE_TRACE") {
                eprintln!(
                    "page-trace: resume {} override check {}: at the cut {:?}, now {:?}",
                    self.cx.node().raw(),
                    str_of(v, f.0),
                    x0.map(|x| v.render(x)),
                    x1.map(|x| v.render(x))
                );
            }
            if x1 != x0 {
                let loc = self.loc_of(f);
                self.st.override_global(loc, x1);
            }
        }
        for e in list_of(v, a(1)) {
            let ys = list_of(v, e);
            if ys.len() < 17 {
                continue;
            }
            let n = |i: usize| int_of(v, ys[i]);
            let mut l = crate::nest::Level::new(
                i32::try_from(n(0)).unwrap_or(1),
                n(1),
                n(2),
                n(3) != 0,
                list_of(v, ys[11]),
            );
            l.list = crate::nest::of_values(list_of(v, ys[4]));
            l.fold = FoldState {
                sf: i32::try_from(n(5)).unwrap_or(1000),
                pd: i32::try_from(n(6)).unwrap_or(IGNORE_DEPTH),
                since_bp: usize::try_from(n(7)).unwrap_or(0),
            };
            l.par = (ys[8] != ValueId::UNIT).then(|| (n(8), n(9)));
            l.prev_graf = n(10);
            l.gid = u32::try_from(n(12)).unwrap_or(0);
            l.save_base = usize::try_from(n(13)).unwrap_or(0);
            l.def_base = usize::try_from(n(14)).unwrap_or(0);
            l.open_stamp = u(ys[15]);
            l.ag = toks_of(v, Some(ys[16]));
            l.clang = ys.get(17).map_or(0, |&x| int_of(v, x));
            l.mode_line = ys.get(18).and_then(|&x| crate::cut::line_mark_of(v, x));
            l.mode_place = ys.get(19).and_then(|&x| crate::cut::place_of(v, x));
            self.nest.push(l);
        }
        self.conds = list_of(v, a(2))
            .iter()
            .map(|&c| u8::try_from(int_of(v, c)).unwrap_or(0))
            .collect();
        self.cond_openers.clear();
        self.if_codes = list_of(v, a(3))
            .iter()
            .map(|&c| i32::try_from(int_of(v, c)).unwrap_or(0))
            .collect();
        let m = list_of(v, a(5));
        let n = |i: usize| m.get(i).map_or(0, |&y| int_of(v, y));
        self.next_lid = n(0);
        self.last_par = (n(1), n(2));
        self.lines_entered = n(3);
        self.rd.eof = n(5) != 0;
        self.rd.radix = i32::try_from(n(6)).unwrap_or(0);
        self.rd.cur_order = crate::val::order(n(7));
        self.pdf_occ = usize::try_from(n(8)).unwrap_or(0);
        self.muts = 0;
        self.read_back_done = n(10) != 0;
        self.rd.astate = (n(11) != 0).then(|| n(12));
        self.rd.aopen = n(13);
        self.rd.claim_rest = n(14) != 0;
        self.hint_void = n(15) != 0;
        self.rd.no_pull = n(16) != 0;
        self.rec_load = n(17) != 0;
        self.cond_loaded = n(18) != 0;
        if m.len() > 20 {
            self.rd.ic_prev = i32::try_from(n(19)).unwrap_or(0);
            self.rd.ic_space = i32::try_from(n(20)).unwrap_or(0);
        }
        if n(21) != 0 {
            self.st.page_params_changed_before();
        }
        Ok(())
    }
}

/// The candidate number of a resume after a run that closed its scope
/// inside a level of its own ([`Run::close_resume`]): no candidate's.
pub(crate) const CLOSE_K: u32 = u32::MAX;

/// The candidate number of the rest of a piece cut at a candidate
/// ([`Run::fold_here`]): one for every candidate, so the rest is the same
/// node wherever the piece is cut (docs/spec-continuations.md §2.1).
pub(crate) const CUT_K: u32 = 0;

impl Run<'_, '_> {
    /// A run that closed the engine scope it ran in with a level of its
    /// own open ([`Run::closed_scope`]): its rest, the continuation taken
    /// at the close ([`Run::close_cont`]), runs as a resume after it,
    /// outside the scope, from the field `cont:<node>:<CLOSE_K>` it
    /// reads as a cut piece's rest reads its own.
    pub(crate) fn close_resume(&mut self) {
        let Some(c) = self.close_cont else { return };
        let v = self.v;
        let pid = v.int(i64::from_ne_bytes(self.cx.node().raw().to_ne_bytes()));
        let flags = i64::from(self.top) | (i64::from(self.doc) << 1);
        self.cx.define_with(
            cont_field(v, pid, CLOSE_K),
            v.list(vec![c, v.int(-1)]),
            Locality::Global,
        );
        self.cx.follow(
            self.ops.resume,
            vec![v.int(flags), pid, v.int(i64::from(CLOSE_K))],
        );
    }
}

/// The field a piece cut at candidate `k` defines for its rest
/// (`cont:<piece>:<k>`, Global): `[cont, claim guess]`, the continuation
/// ([`Run::cont_encode`]) and the siblings the rest takes where the
/// piece's text says so (-1: decided by the rest's run).
pub(crate) fn cont_field(v: &Values, pid: ValueId, k: u32) -> Field {
    v.field(&format!("cont:{}:{k}", int_of(v, pid)))
}

/// Where in a continuation ([`Run::cont_encode`]) the sibling a load's
/// rest goes on with is, if the cut left it one ([`Run::leave_peeked`]).
const PEEKED: usize = 7;

/// The rest of a piece after a cut: arguments `[flags, piece, k]`, the
/// piece's text kind, the cutting piece's node and [`CUT_K`] (a cut at a
/// candidate) or [`CLOSE_K`] (a close): nothing of the piece's state or of
/// where it was cut, so a changed state at the cut, or a cut at another
/// candidate, reruns the same node (docs/spec-continuations.md §2.1). Its
/// continuation and claim guess it reads from the piece's field
/// ([`cont_field`]). It runs the input left in the groups left open, as
/// the piece would have gone on, reading what the finishers before it
/// defined.
pub(crate) struct Resume(pub Shared);

impl Operation for Resume {
    fn name(&self) -> &'static str {
        "resume"
    }
    /// A piece's rest: dead input after a fatal error.
    fn text(&self) -> bool {
        true
    }
    /// Each runs its own text: a counter one steps is not another's.
    fn alike(&self) -> bool {
        false
    }
    fn may_define(&self, _: &[ValueId], _: &Values) -> MayDefine {
        MayDefine::Any
    }
    /// Its brackets are its run's: the text they would be predicted
    /// from is its continuation, a field, not its arguments.
    fn effect(&self, _: &[ValueId], _: &Values) -> Effect {
        Effect::Pending
    }
    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let _nt = crate::exec::NodeTimer::new(self.name(), cx.node().raw());
        let _busy = crate::exec::Busy::new(&ops(&self.0).watch, 1, cx.node().raw());
        let args = cx.args().to_vec();
        let o = ops(&self.0);
        let t0 = std::time::Instant::now();
        let mut text = ValueId::UNIT;
        let out = run_node(cx, o, |r| {
            let v = r.v;
            let a = |i: usize| args.get(i).copied().unwrap_or(ValueId::UNIT);
            let k = u32::try_from(int_of(v, a(2))).unwrap_or(0);
            // (its continuation, the piece's field; none yet: the piece's
            // definition re-asks it when filed)
            let Some(c) = r.eng_read(cont_field(v, a(1), k))? else {
                return Ok(());
            };
            let xs = list_of(v, c);
            let cont = xs.first().copied().unwrap_or(ValueId::UNIT);
            r.cont_val = Some(cont);
            r.cont_guess = xs
                .get(1)
                .and_then(|&g| v.as_int(g))
                .and_then(|n| usize::try_from(n).ok());
            text = cont;
            // (on from a checkpoint of its last run on this continuation,
            // `crate::resume`; checkpoints taken as it goes)
            r.cont_text(cont)?;
            r.cont_state(cont, a(1))?;
            if let Some(&x) = list_of(v, cont).get(PEEKED) {
                r.take_peeked(x)?;
            }
            if crate::cut::check() {
                r.cut_check(cont);
            }
            r.run_all()
        });
        if crate::exec::prof_flag!("PHITEX_TEX_TIME") && t0.elapsed().as_millis() > 200 {
            let v = cx.values();
            let text = v.render(text);
            let cut: String = text.chars().take(600).collect();
            crate::exec::later(format!(
                "longrun: resume {} {:.0} ms: {cut}",
                cx.node().raw(),
                t0.elapsed().as_secs_f64() * 1e3
            ));
        }
        out
    }
}

/// Two lists each sorted by field then standing first, merged in that
/// order, `a`'s before `b`'s at a tie: a stable sort of `a` then `b`.
fn merge_stable(
    a: impl Iterator<Item = (ValueId, i64, ValueId)>,
    b: Vec<(ValueId, i64, ValueId)>,
) -> Vec<(ValueId, i64, ValueId)> {
    let key = |x: &(ValueId, i64, ValueId)| (x.0.raw(), x.1 == 0);
    let mut out = Vec::with_capacity(b.len());
    let mut b = b.into_iter().peekable();
    for x in a {
        while let Some(y) = b.next_if(|y| key(y) < key(&x)) {
            out.push(y);
        }
        out.push(x);
    }
    out.extend(b);
    out
}

/// The kind of a name's value in a piece's check data: 0 none (`UNIT`), 1
/// what reached the piece ([`BEFORE_PIECE`]), 2 a value (`[value]` or
/// `[]`), 3 what reached the piece plus steps ([`super::before_plus`]).
fn kv_kind(v: &Values, kv: ValueId) -> i64 {
    if kv == ValueId::UNIT {
        0
    } else if kv == v.str(BEFORE_PIECE) {
        1
    } else if super::reaching_plus(v, kv).is_some() {
        3
    } else {
        2
    }
}

/// The names standing at candidate `k` from a piece's check data's
/// index (the third part, without values): each `(field, standing,
/// kind, stretch)`, the stretch's number in the check data; and the
/// candidates' cut flags' list.
pub(crate) fn names_index_at(
    v: &Values,
    index: ValueId,
    k: u32,
) -> Vec<(ValueId, ValueId, i64, usize)> {
    let k = i64::from(k);
    list_of(v, index)
        .as_chunks::<5>()
        .0
        .iter()
        .enumerate()
        .filter(|(_, s)| int_of(v, s[3]) <= k && k < int_of(v, s[4]))
        .map(|(i, s)| (s[0], s[1], int_of(v, s[2]), i))
        .collect()
}

/// A definition the run made: its field, whether it stands, its
/// location, its stamp, whether local and the group it was made in
/// ([`State::defined_stamped`]).
type RunDef = (Field, bool, Loc, u64, bool, Option<u32>);

/// A field's name over a stretch of candidates `[lo, hi)`: the field,
/// how its definition stands (0 not, 1 as a definition, else
/// [`stands_as_steps`]), its value there.
type Stretch = (ValueId, i64, ValueId, usize, usize);

/// A standing name's code in a piece's check data for steps `b` the run
/// made of an integer register it never read, after the candidate: bit 1
/// set, `b` above the two low bits ([`steps_standing`]).
pub(crate) fn stands_as_steps(b: i32) -> i64 {
    (i64::from(b) << 2) | 2
}

/// The steps a standing name's code holds ([`stands_as_steps`]), if it is
/// one of steps.
pub(crate) fn steps_standing(code: i64) -> Option<i32> {
    (code & 2 != 0).then(|| i32::try_from(code >> 2).unwrap_or(0))
}

/// What a piece's names at its candidates are made of
/// ([`Run::check_data`]): a candidate's names are its locals, the
/// definitions after it, its restored bindings and the files written
/// after it, by field, a standing definition first, the first of a
/// field kept (at a tie, in that order).
struct NameSources<'a> {
    n: usize,
    marks: &'a [CandMark],
    is_last: &'a [bool],
    locals: &'a [(Loc, Field)],
    defs: &'a [RunDef],
    held: &'a [(Field, Loc, Option<ValueId>)],
    streams: &'a [Vec<Field>],
    at: &'a crate::state::AtCandidates,
}

/// One source of a field's name ([`NameSources::by_field`]): its rank
/// at a tie (not standing, source, place in it), whether it stands, the
/// candidates it covers and the location its value is read at (none: no
/// value).
struct NameSource {
    rank: (bool, u8, usize),
    stands: bool,
    covers: Vec<(usize, usize)>,
    loc: Option<Loc>,
}

impl NameSources<'_> {
    /// Every candidate's names, each made in full, folded into stretches.
    fn by_candidate(
        &self,
        kv_at: &dyn Fn(usize, Loc) -> ValueId,
        code: &dyn Fn(usize, Loc, bool) -> i64,
    ) -> Vec<Stretch> {
        let mut open: phitex_defuse::FxHashMap<ValueId, (i64, ValueId, usize, usize)> =
            phitex_defuse::FxHashMap::default();
        let mut stretches: Vec<Stretch> = Vec::new();
        for (i, m) in self.marks.iter().enumerate() {
            if !self.is_last[i] {
                let kv_of = |l: Loc| kv_at(i, l);
                // (a binding local to a group of the run open at the
                // candidate, restored at the group's close after it: the
                // routine runs inside that group and sees the binding,
                // which the run's end no longer holds, §1012)
                let restored =
                    self.held
                        .iter()
                        .filter_map(|&(f, l, end)| match self.at.get(i, l) {
                            Some(AtVal::Known(x)) if x != end => Some((f.0, 0, kv_of(l))),
                            _ => None,
                        });
                let mut streams: Vec<(ValueId, i64, ValueId)> = self.streams[i]
                    .iter()
                    .map(|f| (f.0, 0, ValueId::UNIT))
                    .collect();
                streams.sort_by_key(|x| x.0.raw());
                let names = merge_stable(restored, streams);
                let after = self
                    .defs
                    .iter()
                    .filter(|d| d.3 > m.stamp && !(d.4 && d.5.is_some_and(|g| g > m.gids)))
                    .map(|d| (d.0.0, code(i, d.2, d.1), kv_of(d.2)));
                let own = merge_stable(after, names);
                let locals = self.locals.iter().map(|&(l, f)| (f.0, 0, kv_of(l)));
                let mut names = merge_stable(locals, own);
                names.dedup_by_key(|x| x.0);
                for (f, g, kv) in names {
                    match open.get_mut(&f) {
                        Some(o) if o.0 == g && o.1 == kv => o.3 = i,
                        _ => {
                            if let Some(o) = open.insert(f, (g, kv, i, i)) {
                                stretches.push((f, o.0, o.1, o.2, o.3 + 1));
                            }
                        }
                    }
                }
            }
            // (a name this candidate's names lack ends its stretch)
            open.retain(|&f, o| {
                if o.3 == i {
                    return true;
                }
                stretches.push((f, o.0, o.1, o.2, o.3 + 1));
                false
            });
        }
        stretches.extend(open.into_iter().map(|(f, o)| (f, o.0, o.1, o.2, o.3 + 1)));
        stretches
    }

    /// The stretches field by field, the candidates in the run's order
    /// (their stamps, groups and contributions growing): a definition
    /// covers the candidates before it that its group is open at, a
    /// value changes only where a candidate holds the location, so a
    /// field's name is looked at only where one of its sources changes.
    fn by_field(
        &self,
        kv_at: &dyn Fn(usize, Loc) -> ValueId,
        code: &dyn Fn(usize, Loc, bool) -> i64,
    ) -> Vec<Stretch> {
        let n = self.n;
        let lasts: Vec<usize> = (0..n).filter(|&i| self.is_last[i]).collect();
        let mut out: Vec<Stretch> = Vec::new();
        let mut cuts: Vec<usize> = Vec::new();
        for (f, mut srcs) in self.sources() {
            srcs.sort_by_key(|s| s.rank);
            cuts.clear();
            cuts.extend([0, n]);
            for &i in &lasts {
                cuts.extend([i, i + 1]);
            }
            for s in &srcs {
                for &(a, b) in &s.covers {
                    cuts.extend([a, b]);
                }
                if let Some(l) = s.loc {
                    cuts.extend(self.at.history(l).iter().map(|x| x.0 + 1));
                }
            }
            cuts.retain(|&c| c <= n);
            cuts.sort_unstable();
            cuts.dedup();
            let mut cur: Option<Stretch> = None;
            for w in cuts.windows(2) {
                let (a, b) = (w[0], w[1]);
                let name = if self.is_last[a] {
                    None
                } else {
                    srcs.iter()
                        .find(|s| s.covers.iter().any(|&(lo, hi)| lo <= a && a < hi))
                        .map(|s| match s.loc {
                            Some(l) => (code(a, l, s.stands), kv_at(a, l)),
                            None => (i64::from(s.stands), ValueId::UNIT),
                        })
                };
                match (&mut cur, name) {
                    (Some(c), Some((g, kv))) if c.1 == g && c.2 == kv && c.4 == a => c.4 = b,
                    (_, name) => {
                        if let Some(c) = cur.take() {
                            out.push(c);
                        }
                        cur = name.map(|(g, kv)| (f, g, kv, a, b));
                    }
                }
            }
            if let Some(c) = cur {
                out.push(c);
            }
        }
        out
    }

    /// Each field's sources, with the candidates each covers.
    fn sources(&self) -> phitex_defuse::FxHashMap<ValueId, Vec<NameSource>> {
        let n = self.n;
        let mut by: phitex_defuse::FxHashMap<ValueId, Vec<NameSource>> =
            phitex_defuse::FxHashMap::default();
        for (k, &(l, f)) in self.locals.iter().enumerate() {
            by.entry(f.0).or_default().push(NameSource {
                rank: (true, 0, k),
                stands: false,
                covers: vec![(0, n)],
                loc: Some(l),
            });
        }
        for (k, d) in self.defs.iter().enumerate() {
            // (made after the candidate: a stamp past the candidate's)
            let hi = self.marks.partition_point(|m| m.stamp < d.3);
            // (a local one of a group opened after the candidate: left
            // out there)
            let lo = match d.5 {
                Some(g) if d.4 => self.marks.partition_point(|m| m.gids < g),
                _ => 0,
            };
            by.entry(d.0.0).or_default().push(NameSource {
                rank: (!d.1, 1, k),
                stands: d.1,
                covers: if lo < hi { vec![(lo, hi)] } else { Vec::new() },
                loc: Some(d.2),
            });
        }
        for (k, &(f, l, end)) in self.held.iter().enumerate() {
            let mut covers = Vec::new();
            let mut from = 0;
            for &(j, x) in self.at.history(l) {
                if let AtVal::Known(x) = x
                    && x != end
                {
                    covers.push((from, j + 1));
                }
                from = j + 1;
            }
            by.entry(f.0).or_default().push(NameSource {
                rank: (true, 2, k),
                stands: false,
                covers,
                loc: Some(l),
            });
        }
        let mut written: phitex_defuse::FxHashMap<ValueId, Vec<(usize, usize)>> =
            phitex_defuse::FxHashMap::default();
        for (i, fs) in self.streams.iter().enumerate() {
            for f in fs {
                let c = written.entry(f.0).or_default();
                match c.last_mut() {
                    Some(r) if r.1 == i => r.1 = i + 1,
                    _ => c.push((i, i + 1)),
                }
            }
        }
        for (f, covers) in written {
            by.entry(f).or_default().push(NameSource {
                rank: (true, 3, 0),
                stands: false,
                covers,
                loc: None,
            });
        }
        by
    }
}
