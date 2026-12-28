//! Content-defined cuts: a run ends where its text ends, with a
//! paragraph, a box, a group or a conditional of its own open, and the
//! rest of its work is a continuation node of its own.
//!
//! A document's text is cut into slices (`crate::hints`): its paragraph
//! regions, its commands, and, in a long slice, more cuts the text alone
//! chooses (`hints::cdc_starts`: a line start whose line before hashes
//! to a pattern, a minimum of bytes past the last cut, as rsync's and
//! restic's chunkers cut, so an edit moves the cuts next to it and no
//! other). A run reaching its text's end with something of its own open
//! read on into the next slice (`Run::pull`), claimed, for as long as it
//! stayed open: one node for a whole long block, run from its start
//! again for any edit of it or any read of it that moved.
//!
//! Here such a run may end there instead ([`Run::text_cut`]), where the
//! state is nameable: at its own base level of the input (no file, no
//! token list left, no command in progress), with nothing of it outside
//! what a continuation carries (the nest with its lists, the groups'
//! bindings, the conditionals, the counters, `Run::cont_encode`) and
//! nothing of it pending for the page (no item on the main list since
//! its last candidate). Its definitions are published as any run's;
//! the rest is a resume (`crate::pages::Resume`) placed after it, as at
//! a page-builder candidate (`Run::fold_here`): it reads the global
//! state the way any node does, through its fields, and runs the next
//! slices' text, claimed. An edit before the cut runs the first part
//! again and the continuation only if what it reads moved (its
//! continuation is a field the first part defines); an edit after the
//! cut runs the continuation only.
//!
//! A cut is taken only where the run has done [`Ops::cut_min`] commands
//! or more since its start (a node's overhead stays a small share of
//! its work: plain text reads on as before, a picture's code or a long
//! table of commands is cut), and where what the continuation carries is
//! at most [`MAX_RESIDUE`] items (never a huge half-built box). A cut is
//! only a split of sequential work: the output is the same wherever the
//! cuts are, and none at all (`cut_min` = `u64::MAX`).
//!
//! Group closes ([`Run::group_cut`], docs/spec-group-cuts.md): a brace
//! group or a box of the run's own opened in a macro's expansion is a
//! cut where it closes while that expansion is still being read, only
//! groups of its own owning no list stay open, none of them and no
//! conditional open opened by a macro still being read (what stays
//! open is the document's: an environment's group, not a macro's own),
//! and the state is nameable as above. A box appended to a vertical
//! list at its close is no cut: it is an item for the page, and the
//! candidate after it is where the run may end, under that rule. The
//! closed group's local bindings are gone; the continuation carries
//! the input's levels (the `\aftergroup` tokens the close put back
//! among them), the groups still open and the conditionals. A read
//! inside the closed group that moves (a loop over a list read back
//! from the last run, a box set to measure a footline) runs the piece
//! up to the close again, and the rest only if what it carries or
//! reads moved.
//!
//! A page parameter (§980) changed since the run's last candidate, its
//! marker for the page builder not made yet (`State::pp_dirty`: a
//! `\vsize` set, a group's close restoring a `\topskip`), goes across
//! the cut with the continuation: the cut is at that candidate, so the
//! run's own marker, made at its end, falls after it; the rest makes the
//! marker at its first item, candidate or end, from the parameters as
//! they stand there, as the run would have (`Run::cont_state`). Refused
//! instead (1.0.5), the cut was lost wherever a macro sets one: beamer's
//! `\beamer@calculateheadfoot` sets `\vsize` in every frame, before its
//! `.nav` loop's group (tikz-cd's manual: multicol's `{\topskip\z@
//! \null}` cut at the group's close, no marker after it, left `\topskip`
//! 0pt in force for the pages after).
//!
//! `PHITEX_CUT_CHECK=1`: a continuation, once loaded, is
//! encoded again and compared with the one it was given; a difference
//! is printed (`cut check: ... DIFFERENT`): the state did not go across
//! the cut whole.
//!
//! [`Ops::cut_min`]: crate::run::Ops::cut_min

use phitex_defuse::ValueId;

use crate::run::{R, Run};
use crate::val::{int_of, list_of};

/// The items (the lists' and the groups' bindings) a continuation may
/// carry at most.
pub(crate) const MAX_RESIDUE: usize = 20_000;

/// The commands a run does before it may be cut, by default.
pub(crate) const CUT_MIN: u64 = 3000;

/// The bytes from which a file read in a package load is one the load is cut
/// at ([`Run::load_cut`]): none yet but as told (observe, `PHITEX_LOAD_CUT`).
pub(crate) fn load_cut_min() -> usize {
    crate::exec::obs_str!("PHITEX_LOAD_CUT")
        .and_then(|s| s.parse().ok())
        .unwrap_or(usize::MAX)
}

impl Run<'_, '_> {
    /// At the end of the run's text with something of its own open
    /// ([`Run::open_span`]), where the run would read on into the next
    /// slice: it ends here, its rest a continuation (true), if the state
    /// is nameable here and the cut pays (see the module).
    pub(crate) fn text_cut(&mut self) -> bool {
        if let Some(why) = self.text_cut_refusal() {
            if crate::exec::obs_flag!("PHITEX_CUT_TRACE") {
                eprintln!(
                    "cut: node {} at its text's end after {} commands: none ({why})",
                    self.cx.node().raw(),
                    self.cmds
                );
            }
            return false;
        }
        // (the next slice must be a text's: the rest runs it. Found so,
        // no read: the run reads nothing of the text after its own, so an
        // edit there runs only the continuation, `Ctx::ends_before`)
        if self.cx.ends_before(self.pulled, self.ops.exec) {
            return false;
        }
        if crate::exec::obs_flag!("PHITEX_CUT_TRACE") {
            eprintln!(
                "cut: node {} ({}) at its text's end after {} commands, pulled {}: cut, nest {:?}, conds {}",
                self.cx.node().raw(),
                self.op_name(),
                self.cmds,
                self.pulled,
                self.nest
                    .iter()
                    .map(|l| (l.mode, l.group, l.owns, l.list.len()))
                    .collect::<Vec<_>>(),
                self.conds.len()
            );
        }
        self.muts += 1;
        self.cut = Some(self.cand);
        self.text_cut = true;
        self.ops
            .text_cuts
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        true
    }

    /// At the end of a command that closed a brace group or a box of the
    /// run's own opened in a macro's expansion that is still being read
    /// ([`Run::pop_level`], [`cuts_at_close`]): it ends here, its rest a
    /// continuation (true), where the state is nameable (see the module's
    /// "Group closes").
    ///
    /// No bar of commands: where such a group closes is the macro's text,
    /// the same whatever the run read before it. A bar moved the cut with
    /// the work before it (the `.nav` loop is empty in a clean build's
    /// first round and full in its second), and the pieces after it were
    /// made anew between the rounds: the 112-page beamer deck's clean
    /// build took 1.5 to 1.8 times as long with a bar. Groups opened at a
    /// line's brace, across expansions (an environment's `\begin` and
    /// `\end`) or by `\begingroup` are no cut: LaTeX's and expl3's
    /// `\begingroup` scopes are many and small (a paragraph's start,
    /// `\@ifundefined`), and cut at, amsldoc's clean build took twice as
    /// long at eight threads.
    ///
    /// Only where what stays open is the document's: no group and no
    /// conditional left open was opened by a macro whose expansion is
    /// still being read (each level's and conditional's opener, the token
    /// list it began in, [`crate::input::Input::toks_left`]); those
    /// opened by text, by an expansion that has ended (an environment's
    /// `\begin`) or carried in by a continuation may stay open. A close
    /// inside a macro's own group or conditional is a step of that one
    /// command's work: cut there, a package's macros made a node of each
    /// step of each call, every one reading its working set again
    /// (KOMA's `\scr@sect` around `\@hangfrom` and `\selectfont`,
    /// tkz-tab's examples measured in their own groups: tkz-tab's clean
    /// build 173 s with 13.6k runs against 96 s with 5.3k without group
    /// cuts, 1.0.5's gate); and a group in a macro's conditional is there
    /// on some data only (longtable's `\LT@make@row`, a group once the
    /// `.aux` has the table's widths): the cut appeared in the second
    /// round, its rest and every node after it in the chain made anew
    /// (the icon manuals 30-40 % slower). beamer's frame is cut where it
    /// should be: `\beamer@calculateheadfoot` measures the footline at
    /// the frame's level, nothing open, and `\beamer@setuplinks` runs
    /// the `.nav` loop inside the `beamer@frameslide` environment,
    /// opened by `\begin`, no conditional open (docs/spec-group-cuts.md).
    /// The hot path: a level's close compares its group code and walks
    /// the input's levels for its list; a group's or a conditional's
    /// open walks them for its opener; the run looks at the flag once
    /// per command.
    pub(crate) fn group_cut(&mut self) -> R<bool> {
        let op = self.cx.op();
        // (a package load is one node: its record, `crate::pkgrec`, and its
        // run kept, `crate::pkgmemo`, are of the whole load; cut, they were
        // of what came before its first cut, amsldoc's class 285 of 800
        // definitions, hyperref 535 of 6 700, the rest a node nothing
        // recorded)
        if !self.doc
            || !(op == self.ops.exec || op == self.ops.resume)
            || self.ops.cut_min.load(std::sync::atomic::Ordering::Relaxed) == u64::MAX
            || self.rec_load
        {
            return Ok(false);
        }
        if let Some(why) = self.group_cut_refusal()? {
            if crate::exec::obs_flag!("PHITEX_CUT_TRACE") {
                eprintln!(
                    "cut: node {} at a group's close after {} commands: none ({why}) | {}",
                    self.cx.node().raw(),
                    self.cmds,
                    self.trace_macros()
                );
            }
            return Ok(false);
        }
        if crate::exec::obs_flag!("PHITEX_CUT_TRACE") {
            eprintln!(
                "cut: node {} ({}) at a group's close after {} commands, pulled {}: cut, nest {:?}, conds {}, input levels {} | {}",
                self.cx.node().raw(),
                self.op_name(),
                self.cmds,
                self.pulled,
                self.nest
                    .iter()
                    .map(|l| (l.mode, l.group, l.owns))
                    .collect::<Vec<_>>(),
                self.conds.len(),
                self.input.levels.len(),
                self.trace_macros()
            );
        }
        self.muts += 1;
        self.cut = Some(self.cand);
        self.text_cut = true;
        self.ops
            .group_cuts
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(true)
    }

    /// At the end of a command of a package load, after the start or the end
    /// of a large file it reads: it ends here, its rest a continuation
    /// (true), where the state is nameable; else at the next command where it
    /// is. Where that is is the load's text's alone.
    pub(crate) fn load_cut(&mut self) -> R<bool> {
        let why = self.load_cut_refusal()?;
        if crate::exec::obs_flag!("PHITEX_CUT_TRACE") {
            eprintln!(
                "cut: node {} ({}), a load, after {} commands: {}, conds {}, input levels {} | {}",
                self.cx.node().raw(),
                self.op_name(),
                self.cmds,
                why.unwrap_or("cut"),
                self.conds.len(),
                self.input.levels.len(),
                self.trace_macros()
            );
        }
        if why.is_some() {
            return Ok(false);
        }
        self.rd.load_cut = false;
        self.muts += 1;
        self.cut = Some(self.cand);
        self.text_cut = true;
        Ok(true)
    }

    fn load_cut_refusal(&mut self) -> R<Option<&'static str>> {
        if !self.nest.is_empty() {
            return Ok(Some("a group or a list of its own"));
        }
        if self.cut.is_some() || self.close_cont.is_some() || self.tool_cut.is_some() {
            return Ok(Some("cut already"));
        }
        if !self.ins_pending.is_empty() || !self.kids.is_empty() {
            return Ok(Some("insertions or children"));
        }
        if let Some(why) = self.open_state_refusal() {
            return Ok(Some(why));
        }
        if self.main_items_since(self.cand_marks.last().map_or(0, |m| m.contribs)) {
            return Ok(Some("items pending for the page"));
        }
        if !self.csname_defer.is_empty() {
            return Ok(Some("a look-up put off"));
        }
        if self.rest_blank()? {
            return Ok(Some("blank input left"));
        }
        Ok(None)
    }

    /// Why the run may not end at the group's close it is at with a
    /// continuation, if it may not: the cheap checks first, a look at the
    /// rest of the input and the main list's items last.
    fn group_cut_refusal(&mut self) -> R<Option<&'static str>> {
        // (what stays open across the cut is the document's: no group
        // and no conditional a macro still being read opened, see
        // [`Run::group_cut`])
        if self
            .nest
            .iter()
            .any(|l| l.group != 0 && self.input.toks_left(l.opener))
            || self
                .cond_openers
                .iter()
                .take(self.if_codes.len())
                .any(|&o| self.input.toks_left(o))
        {
            return Ok(Some("a macro's own group or conditional open"));
        }
        // (on the main vertical list, inside groups of its own that own
        // no list: the continuation carries no list, only the groups'
        // bindings, as at a forced candidate inside them,
        // `Run::cuttable_here`; a paragraph or a box of its own open goes
        // on to the close that ends it)
        if !self.nest.iter().all(|l| !l.owns && l.group != 0) {
            return Ok(Some("a list of its own"));
        }
        if self.cut.is_some() || self.close_cont.is_some() || self.tool_cut.is_some() {
            return Ok(Some("cut already"));
        }
        if !self.ins_pending.is_empty() {
            return Ok(Some("insertions pending"));
        }
        if self.kids.iter().any(|k| {
            ![
                self.ops.put,
                self.ops.toolnode,
                self.ops.pdfpage,
                self.ops.xdvpage,
            ]
            .contains(&k.0)
        }) {
            return Ok(Some("children"));
        }
        if let Some(why) = self.open_state_refusal() {
            return Ok(Some(why));
        }
        if self.main_items_since(self.cand_marks.last().map_or(0, |m| m.contribs)) {
            return Ok(Some("items pending for the page"));
        }
        // (a `\\csname` look-up put off: made before the command after
        // it, which may bind its name, `Run::csname_defer`)
        if !self.csname_defer.is_empty() {
            return Ok(Some("a look-up put off"));
        }
        // (a rest of blank input makes no node: the run reads it, as at a
        // candidate, `Run::finish_candidate_at`)
        if self.rest_blank()? {
            return Ok(Some("blank input left"));
        }
        Ok(None)
    }

    /// Why the run may not end here with a continuation, if it may not.
    fn text_cut_refusal(&self) -> Option<&'static str> {
        let op = self.cx.op();
        let checks: [(bool, &'static str); 7] = [
            (
                !(op == self.ops.exec || op == self.ops.resume) || !self.doc || self.rec_load,
                "not a document's piece, or a package load",
            ),
            (
                self.cmds < self.ops.cut_min.load(std::sync::atomic::Ordering::Relaxed),
                "few commands",
            ),
            (
                self.input.levels.iter().any(|l| match l.kind {
                    crate::input::kind::TOKS => l.a < l.b,
                    crate::input::kind::LINE => self.input.line(*l).has_more(),
                    _ => true,
                }),
                "input left",
            ),
            (
                self.kids.iter().any(|k| {
                    ![
                        self.ops.put,
                        self.ops.toolnode,
                        self.ops.pdfpage,
                        self.ops.xdvpage,
                    ]
                    .contains(&k.0)
                }),
                "children",
            ),
            (
                self.cut.is_some() || self.close_cont.is_some() || self.tool_cut.is_some(),
                "cut already",
            ),
            (!self.ins_pending.is_empty(), "insertions pending"),
            (
                self.main_items_since(self.cand_marks.last().map_or(0, |m| m.contribs)),
                "items pending for the page",
            ),
        ];
        checks
            .iter()
            .find(|c| c.0)
            .map(|c| c.1)
            .or_else(|| self.open_state_refusal())
    }

    /// Why the run's state, with something of its own open, is not
    /// nameable here, if it is not: what a continuation does not carry
    /// (a scan, a word, a read-back's child, an alignment, ...). A cut
    /// inside the run's own groups or conditionals, at its text's end
    /// ([`Run::text_cut`]) or at a page-builder candidate
    /// (`Run::finish_candidate_at`), is taken only where it is.
    pub(crate) fn open_state_refusal(&self) -> Option<&'static str> {
        let checks: [(bool, &'static str); 19] = [
            (self.stop_at.is_some(), "a second pass"),
            (
                self.effect != phitex_defuse::Effect::None,
                "the scope closed",
            ),
            (
                self.rd.claim_rest || self.fatal_hit || self.rd.eof,
                "the end",
            ),
            (self.fin.is_some() || self.fin_box.is_some(), "a finisher"),
            (!self.sealed.is_empty(), "sealed lines"),
            (
                !self.lig_buf.is_empty() || self.rd.chars_live.is_some(),
                "a word in progress",
            ),
            (self.interp.is_some(), "interpreting a line"),
            (self.rd.scanner.is_some(), "a scan"),
            (!self.rd.incs.is_empty(), "an incompleat noad"),
            (!self.seeded.is_empty(), "seeded read-backs"),
            (self.defer_hit.is_some(), "a deferred read"),
            (
                self.rb.is_some()
                    || self.read_back_at.is_some()
                    || self.read_point_pending.is_some()
                    || !self.pending_pre.is_empty(),
                "a read-back",
            ),
            (self.mode_zero, "mode zero"),
            (self.lt.sink.is_some(), "a lines sink"),
            (self.pic_child.is_some(), "a picture's child"),
            (self.rd.aopen != 0, "an alignment"),
            (!self.closed.is_empty(), "streams closed"),
            (
                self.nest.iter().any(|l| !matches!(l.mode.abs(), 1 | 102)),
                "math",
            ),
            (self.residue() > MAX_RESIDUE, "a large residue"),
        ];
        checks.iter().find(|c| c.0).map(|c| c.1)
    }

    /// What a continuation would carry here, in items: the nest's lists
    /// and the open groups' bindings and saves.
    fn residue(&self) -> usize {
        self.nest.iter().map(|l| l.list.len()).sum::<usize>() + self.st.saved_len()
    }

    /// `PHITEX_CUT_CHECK`: a resume's continuation `cont`, loaded, is
    /// encoded again and compared with itself (the frames aside: those
    /// are the input, which the run has begun to read).
    pub(crate) fn cut_check(&mut self, cont: ValueId) {
        let v = self.v;
        let Ok((again, _)) = self.cont_encode_with(false, true) else {
            eprintln!(
                "cut check: node {}: no encoding (a stop)",
                self.cx.node().raw()
            );
            return;
        };
        let a = crate::val::list_of(v, cont);
        let b = crate::val::list_of(v, again);
        let diffs: Vec<String> = (1..a.len().max(b.len()))
            .filter(|&i| a.get(i) != b.get(i))
            .map(|i| {
                diff_path(
                    v,
                    &format!("[{i}]"),
                    a.get(i).copied().unwrap_or(ValueId::UNIT),
                    b.get(i).copied().unwrap_or(ValueId::UNIT),
                )
            })
            .collect();
        if diffs.is_empty() {
            eprintln!("cut check: node {}: same", self.cx.node().raw());
        } else {
            eprintln!(
                "cut check: node {}: DIFFERENT {}",
                self.cx.node().raw(),
                diffs.join(" | ")
            );
        }
    }
}

/// The levels whose close may be a cut ([`Run::group_cut`]): a brace
/// group (`{`, `\\bgroup`, §1063) and a box (`\\hbox`, `\\vbox`,
/// `\\vtop`, §1083); never `\\begingroup`, math, an alignment, an
/// insert or the output routine.
pub(crate) fn cuts_at_close(group: i64) -> bool {
    use crate::val::group;
    matches!(
        group,
        group::SIMPLE | group::HBOX | group::ADJUSTED_HBOX | group::VBOX | group::VTOP
    )
}

/// Whether `PHITEX_CUT_CHECK` is set (any build: the tests' check).
pub(crate) fn check() -> bool {
    crate::exec::env_flag!("PHITEX_CUT_CHECK")
}

/// A nest level's `mode_line` as a value ([`line_mark_of`]).
pub(crate) fn line_mark_value(
    v: &phitex_defuse::Values,
    m: Option<crate::run::LineMark>,
) -> ValueId {
    let Some((n, mine, name, own)) = m else {
        return ValueId::UNIT;
    };
    let opt = |x: Option<ValueId>| v.list(x.into_iter().collect());
    v.list(vec![
        opt(n.map(|n| v.int(n))),
        v.int(mine),
        opt(name),
        opt(own.map(|(a, b)| {
            v.list(vec![
                v.int(i64::from_ne_bytes(a.to_ne_bytes())),
                v.int(i64::from(b)),
            ])
        })),
    ])
}

/// [`line_mark_value`]'s mark.
pub(crate) fn line_mark_of(v: &phitex_defuse::Values, x: ValueId) -> Option<crate::run::LineMark> {
    let [n, mine, name, own] = list_of(v, x)[..] else {
        return None;
    };
    let first = |x: ValueId| list_of(v, x).first().copied();
    Some((
        first(n).map(|n| int_of(v, n)),
        int_of(v, mine),
        first(name),
        first(own).and_then(|o| match list_of(v, o)[..] {
            [a, b] => Some((
                u64::from_ne_bytes(int_of(v, a).to_ne_bytes()),
                u32::try_from(int_of(v, b)).ok()?,
            )),
            _ => None,
        }),
    ))
}

/// A nest level's `mode_place` as a value ([`place_of`]).
pub(crate) fn place_value(v: &phitex_defuse::Values, p: Option<&crate::run::DiagPlace>) -> ValueId {
    let Some((a, n, b, s, k, o)) = p else {
        return ValueId::UNIT;
    };
    v.list(vec![
        *a,
        v.int(*n),
        *b,
        v.str(s),
        v.int(i64::try_from(*k).unwrap_or(0)),
        o.map_or(ValueId::UNIT, |o| {
            v.int(i64::from_ne_bytes(o.to_ne_bytes()))
        }),
    ])
}

/// [`place_value`]'s place.
pub(crate) fn place_of(v: &phitex_defuse::Values, x: ValueId) -> Option<crate::run::DiagPlace> {
    let [a, n, b, s, k, o] = list_of(v, x)[..] else {
        return None;
    };
    Some((
        a,
        int_of(v, n),
        b,
        crate::val::str_of(v, s),
        usize::try_from(int_of(v, k)).unwrap_or(0),
        (o != ValueId::UNIT).then(|| u64::from_ne_bytes(int_of(v, o).to_ne_bytes())),
    ))
}

/// A value shortened for a trace line.
fn short(v: &phitex_defuse::Values, x: ValueId) -> String {
    let s = v.render(x);
    if s.len() > 160 {
        let mut k = 160;
        while !s.is_char_boundary(k) {
            k -= 1;
        }
        format!("{}…", &s[..k])
    } else {
        s
    }
}

/// The first place two values differ, by list index ([`Run::cut_check`]).
pub(crate) fn diff_path(v: &phitex_defuse::Values, at: &str, a: ValueId, b: ValueId) -> String {
    let (xa, xb) = (list_of(v, a), list_of(v, b));
    if !xa.is_empty() && !xb.is_empty() && xa.len() == xb.len() {
        let d: Vec<usize> = (0..xa.len()).filter(|&i| xa[i] != xb[i]).collect();
        if d.len() == 1 {
            return diff_path(v, &format!("{at}[{}]", d[0]), xa[d[0]], xb[d[0]]);
        }
        if d.len() > 1 && d.len() <= 4 {
            return d
                .iter()
                .map(|&i| diff_path(v, &format!("{at}[{i}]"), xa[i], xb[i]))
                .collect::<Vec<_>>()
                .join(" ; ");
        }
    }
    format!("{at}: resumed {} whole {}", short(v, a), short(v, b))
}
