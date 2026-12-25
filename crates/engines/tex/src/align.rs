//! Alignment (§768–§812): `\halign` and `\valign` as groups. The whole alignment is a
//! group whose list holds the rows; each entry is a group of its own
//! whose kind carries the row so far. The preamble is the field
//! `align:<id>`; `align_state` (§309) and the alignments open are the
//! run's own (`Run::astate`, `Run::aopen`): an alignment never crosses
//! a node. tex.web's modes tell the two apart: an `\halign`'s level is
//! in -vmode and its entries in -hmode, a `\valign`'s the other way
//! round (§775, §786).
//!
//! The kinds' extras: the alignment `["align", spec code, size, saved
//! align_state]`; an entry `["cell", column, first column of its span,
//! the entry's nodes before a \span, the row so far, its adjustments,
//! omitted, alignment id]`; `\noalign` `[alignment id]`.

use phitex_defuse::ValueId;
use phitex_typeset::align::{
    AlignColumn, TAB_SKIP, column_widths, pack_entry, pack_row, prototype, set_alignment,
};
use phitex_typeset::glue::Glue;
use phitex_typeset::node::{GlueKind, GlueNode, List, Node};
use phitex_typeset::pack::Spec;

use crate::build::Mode;
use crate::fields::Par;
use crate::nodes::{self, Side};
use crate::run::{R, Run};
use crate::val::{
    Tok, cmd, glue_of, glue_value, group, int_of, list_of, str_of, toks_of, toks_value,
};

const SPAN_CODE: i32 = 256;
const CR_CODE: i32 = 257;
const CR_CR_CODE: i32 = 258;
const TABSKIP_LOC: i32 = 2893;

/// The preamble: `[tabskip before column 0, [[u, v, tabskip after]…],
/// the periodic part's next column or -1]`.
struct Preamble {
    tab0: Glue,
    cols: Vec<(Vec<Tok>, Vec<Tok>, Glue)>,
    looping: i64,
}

impl Preamble {
    fn encode(&self, v: &phitex_defuse::Values) -> ValueId {
        let cols = self
            .cols
            .iter()
            .map(|(u, w, g)| v.list(vec![toks_value(v, u), toks_value(v, w), glue_value(v, g)]))
            .collect();
        v.list(vec![
            glue_value(v, &self.tab0),
            v.list(cols),
            v.int(self.looping),
        ])
    }

    fn decode(v: &phitex_defuse::Values, x: Option<ValueId>) -> Preamble {
        let xs = x.map(|x| list_of(v, x)).unwrap_or_default();
        let cols = xs
            .get(1)
            .map(|&c| list_of(v, c))
            .unwrap_or_default()
            .into_iter()
            .map(|c| {
                let ys = list_of(v, c);
                (
                    toks_of(v, ys.first().copied()),
                    toks_of(v, ys.get(1).copied()),
                    glue_of(v, ys.get(2).copied()),
                )
            })
            .collect();
        Preamble {
            tab0: glue_of(v, xs.first().copied()),
            cols,
            looping: xs.get(2).map_or(-1, |&y| int_of(v, y)),
        }
    }
}

fn tab_glue(g: Glue) -> Node {
    Node::Glue(GlueNode {
        spec: g,
        kind: GlueKind::Param(TAB_SKIP),
        own_spec: false,
        leader: None,
    })
}

crate::expand::cs_once!(uend_tok, "\u{10FFFE}uend");

impl Run<'_, '_> {
    // ---------------------------------------------------- align_state

    fn align_open(&self) -> bool {
        self.rd.aopen > 0
    }

    pub(crate) fn astate(&mut self) -> i64 {
        if let Some(s) = self.rd.astate {
            return s;
        }
        // (run-local: a node begins outside every alignment, §324)
        let s = 1_000_000;
        self.rd.astate = Some(s);
        s
    }

    pub(crate) fn set_astate(&mut self, s: i64) {
        self.rd.astate = Some(s);
    }

    /// The end of a u template (§324): `align_state` becomes 0.
    pub(crate) fn align_u_end(&mut self) {
        if self.align_open() && self.astate() > 500_000 {
            self.set_astate(0);
        }
    }

    /// §325 and §390's `while (state=token_list) and (loc=null) and
    /// (token_type<>v_template) do end_token_list`: the token lists on
    /// top read to their end are popped, a u template among them
    /// (`end_token_list` of a `u_template`, §324: `align_state` becomes
    /// 0 there). A u template's end is its marker token here, the only
    /// token left of a template read to its end: taken now, not where a
    /// later read would reach it. siunitx's S column reads the template's
    /// last token as a macro's delimiter (`\__siunitx_table_collect_begin:w
    /// #1 \ignorespaces`), and its cell then counts braces from 0: its
    /// `\if_false: { \fi:` lets `\cs_set_protected:Npn \cr` read `\cr`
    /// without ending the entry.
    pub(crate) fn end_spent_lists(&mut self) {
        loop {
            self.input.pop_spent();
            let u = uend_tok();
            let Some(l) = self.input.levels.last_mut() else {
                return;
            };
            if l.kind == crate::input::kind::TOKS
                && l.a < l.b
                && l.a + 1 == l.b
                && self.input.arena.at(l.a) == u
            {
                l.a += 1;
                self.align_u_end();
            } else {
                return;
            }
        }
    }

    /// §342, §347, §357 for `cur`: braces count in `align_state`; a tab
    /// or `\cr` at `align_state` 0 inserts the v template (§789). True if
    /// `cur` was taken.
    pub(crate) fn align_token(&mut self) -> R<bool> {
        let c = self.cur.cmd;
        let brace =
            !self.cur.tok.is_cs_or_active() && (c == cmd::LEFT_BRACE || c == cmd::RIGHT_BRACE);
        let tab = c == cmd::TAB_MARK || c == cmd::CAR_RET;
        if !(brace || tab) || !self.align_open() {
            return Ok(false);
        }
        let s = self.astate();
        if brace {
            self.set_astate(if c == cmd::LEFT_BRACE { s + 1 } else { s - 1 });
            return Ok(false);
        }
        if crate::exec::obs_flag!("PHITEX_TEX_TRACE") {
            eprintln!("    align: {:?} state {s}", self.cur.tok);
        }
        if s != 0 {
            return Ok(false);
        }
        let Some(cell) = self.cur_cell() else {
            return Ok(false);
        };
        let v = self.v;
        let x = |i: usize| cell.get(i).map_or(0, |&y| int_of(v, y));
        let pre = self.preamble(x(7))?;
        let col = usize::try_from(x(1)).unwrap_or(0);
        let mut toks = if x(6) != 0 {
            Vec::new()
        } else {
            pre.cols.get(col).map(|c| c.1.clone()).unwrap_or_default()
        };
        toks.push(Tok::cs(&format!("\u{10FFFE}endv:{}", self.cur.chr)));
        self.push_toks(toks);
        self.set_astate(1_000_000);
        Ok(true)
    }

    /// The innermost entry's kind extra (`cur_align`).
    fn cur_cell(&self) -> Option<Vec<ValueId>> {
        let v = self.v;
        // the run's own levels, innermost out (an alignment is never
        // split across nodes)
        let is_cell = |xs: &[ValueId]| xs.first().map(|&t| str_of(v, t)).as_deref() == Some("cell");
        if let Some(l) = self
            .nest
            .iter()
            .rev()
            .find(|l| l.group == group::ALIGN && is_cell(&l.extra))
        {
            return Some(l.extra.clone());
        }
        None
    }

    fn preamble(&mut self, asid: i64) -> R<Preamble> {
        let x = self.get(&format!("align:{asid}"))?;
        Ok(Preamble::decode(self.v, x))
    }

    // ------------------------------------------------------ init_align

    /// `init_align` (§774–§784): `\halign` in vertical mode or in a
    /// display (§775: the rows go to the vertical list around it, §1206),
    /// `\valign` in horizontal mode.
    pub(crate) fn init_align(&mut self, md: &Mode) -> R<()> {
        let v = self.v;
        let display = md.m == 203;
        let valign = md.m.abs() == 102;
        // §776: an alignment in a display must come first in it
        if display {
            let open = self.level_of(md.lid).is_some_and(|l| !l.list.is_empty())
                || self.rd.incs.iter().any(|(l, _)| *l == md.lid);
            if open {
                self.log("error", "Improper \\halign inside $$'s")?;
                // §719 flush_math
                if let Some(l) = self.level_of(md.lid) {
                    l.list.clear();
                }
                self.muts += 1;
                self.rd.incs.retain(|(l, _)| *l != md.lid);
            }
        }
        let saved = if self.align_open() {
            self.astate()
        } else {
            1_000_000
        };
        self.rd.aopen += 1;
        self.set_astate(-1_000_000);
        let spec = if self.scan_keyword("to")? {
            (0, self.scan_normal_dimen()?)
        } else if self.scan_keyword("spread")? {
            (1, self.scan_normal_dimen()?)
        } else {
            (1, 0)
        };
        self.scan_left_brace()?;
        // §777: "at this point, cur_cmd = left_brace"
        self.set_astate(-1_000_000);
        let extra = vec![
            v.str("align"),
            v.int(spec.0),
            v.int(i64::from(spec.1)),
            v.int(saved),
            v.int(i64::from(display)),
        ];
        // the alignment: a level of the nest owning the rows' list, its
        // `aux` the list's around it (§774 `push_nest`; §775: a display's
        // the vertical list's)
        let m = if valign {
            let sf = self.space_factor(md)?;
            crate::build::sf_value(v, sf)
        } else {
            let pd = self.prev_depth(md)?;
            v.list(vec![v.int(crate::nodes::T_PD), v.int(i64::from(pd))])
        };
        let asid = self.push_list(if valign { -102 } else { -1 }, group::ALIGN, extra);
        self.append(asid, m);
        // §777
        let mut tab = self.gpar(Par::tabskip)?;
        let mut pre = Preamble {
            tab0: tab,
            cols: Vec::new(),
            looping: -1,
        };
        loop {
            // §779: the u part
            let mut u = Vec::new();
            loop {
                self.get_preamble_token(&mut tab)?;
                let c = self.cur.cmd;
                if c == cmd::MAC_PARAM {
                    break;
                }
                if (c == cmd::TAB_MARK || c == cmd::CAR_RET) && self.astate() == -1_000_000 {
                    if u.is_empty() && pre.looping < 0 && c == cmd::TAB_MARK {
                        pre.looping = i64::try_from(pre.cols.len()).unwrap_or(0);
                    } else {
                        self.log("error", "Missing # inserted in alignment preamble")?;
                        self.back_cur();
                        break;
                    }
                } else if c != cmd::SPACER || !u.is_empty() {
                    u.push(self.cur.tok);
                }
            }
            // §783: the v part
            let mut w = Vec::new();
            loop {
                self.get_preamble_token(&mut tab)?;
                let c = self.cur.cmd;
                if (c == cmd::TAB_MARK || c == cmd::CAR_RET) && self.astate() == -1_000_000 {
                    break;
                }
                if c == cmd::MAC_PARAM {
                    self.log("error", "Only one # is allowed per tab")?;
                    continue;
                }
                w.push(self.cur.tok);
            }
            pre.cols.push((u, w, tab));
            if self.cur.cmd == cmd::CAR_RET {
                break;
            }
        }
        let p = pre.encode(v);
        self.set(&format!("align:{asid}"), p, true);
        // REDUCE-GAP: tex.web opens a second align_group here, for the
        // entries and what comes between rows; the entries' groups are
        // opened per entry, and between rows the alignment's group holds.
        self.every_cr_then_peek()
    }

    /// `\everycr` (§799), then `align_peek` reads what follows it.
    fn every_cr_then_peek(&mut self) -> R<()> {
        let e = self.par(Par::everycr)?;
        let toks = toks_of(self.v, e);
        self.push_toks(toks);
        self.push_toks(vec![Tok::cs("\u{10FFFE}alignpeek")]);
        Ok(())
    }

    /// `get_preamble_token` (§782).
    fn get_preamble_token(&mut self, tab: &mut Glue) -> R<()> {
        loop {
            self.get_token();
            self.ck()?;
            while self.cur.cmd == cmd::TAB_MARK && self.cur.chr == SPAN_CODE {
                self.get_token();
                self.ck()?;
                if self.cur.cmd > cmd::MAX_COMMAND {
                    self.expand();
                    self.ck()?;
                    self.get_token();
                    self.ck()?;
                }
            }
            if self.cur.cmd == cmd::ASSIGN_GLUE && self.cur.chr == TABSKIP_LOC {
                self.scan_optional_equals()?;
                let g = self.scan_glue(2)?;
                let global = self.ipar(Par::globaldefs)? > 0;
                let gv = glue_value(self.v, &g);
                self.set_par(Par::tabskip, gv, global);
                *tab = g;
                continue;
            }
            return Ok(());
        }
    }

    // ------------------------------------------------------ align_peek

    /// `align_peek` (§785), in the alignment's group.
    pub(crate) fn align_peek(&mut self, md: &Mode) -> R<()> {
        let v = self.v;
        loop {
            self.set_astate(1_000_000);
            // (e-TeX: a protected macro is not expanded here)
            loop {
                self.get_x_or_protected()?;
                self.ck()?;
                if self.cur.cmd != cmd::SPACER {
                    break;
                }
            }
            match self.cur.cmd {
                cmd::NO_ALIGN => {
                    self.scan_left_brace()?;
                    // §785: a group sharing the alignment's list
                    self.push_group(md.m, md.lid, group::NO_ALIGN, vec![v.int(md.lid)]);
                    if md.m == -1 {
                        self.normal_paragraph()?;
                    }
                    return Ok(());
                }
                cmd::RIGHT_BRACE => return self.fin_align(md),
                cmd::CAR_RET if self.cur.chr == CR_CR_CODE => {}
                _ => {
                    // init_row (§786), init_span, init_col
                    let pre = self.preamble(md.lid)?;
                    let omit = self.init_col(md.lid, 0)?;
                    let row = v.list(vec![nodes::encode(
                        v,
                        &tab_glue(pre.tab0),
                        &Side::default(),
                    )]);
                    let extra = vec![
                        v.str("cell"),
                        v.int(0),
                        v.int(0),
                        v.list(Vec::new()),
                        row,
                        v.list(Vec::new()),
                        v.int(i64::from(omit)),
                        v.int(md.lid),
                    ];
                    return self.push_entry(md.m == -102, extra);
                }
            }
        }
    }

    /// `init_span` (§787): an entry's level, in -hmode for `\halign`
    /// (space factor 1000), in -vmode for `\valign` (depth ignored,
    /// `normal_paragraph`).
    fn push_entry(&mut self, valign: bool, extra: Vec<ValueId>) -> R<()> {
        self.push_list(if valign { -1 } else { -102 }, group::ALIGN, extra);
        if valign {
            self.normal_paragraph()?;
        }
        Ok(())
    }

    /// The innermost entry's `\omit` (its kind extra's).
    fn set_cell_omit(&mut self, omit: bool) {
        let v = self.v;
        if let Some(l) = self.top_mut()
            && let Some(x) = l.extra.get_mut(6)
        {
            *x = v.int(i64::from(omit));
        }
    }

    /// `init_col` (§788) with `cur` the entry's first token: true if
    /// `\omit`.
    fn init_col(&mut self, asid: i64, col: usize) -> R<bool> {
        if self.cur.cmd == cmd::OMIT {
            self.set_astate(0);
            return Ok(true);
        }
        self.back_cur();
        let pre = self.preamble(asid)?;
        let mut u = pre.cols.get(col).map(|c| c.0.clone()).unwrap_or_default();
        u.push(uend_tok());
        self.push_toks(u);
        Ok(false)
    }

    // ------------------------------------------------- fin_col, fin_row

    /// `do_endv` (§1131): the end of an entry's v template.
    pub(crate) fn do_endv(&mut self, md: &Mode) -> R<()> {
        let v = self.v;
        // `end_graf`: a paragraph begun in a `\valign`'s entry ends
        // (its group is the entry's)
        let mut md = md.clone();
        if md.m == 102 && md.group == group::ALIGN {
            self.end_graf(&md)?;
            md = self.mode()?;
        }
        let md = &md;
        let is_cell = md.group == group::ALIGN
            && md.extra.first().map(|&t| str_of(v, t)).as_deref() == Some("cell");
        if !is_cell {
            return self.log("error", "Extra alignment tab");
        }
        self.fin_col(md)
    }

    /// `fin_col` (§791–§796) and `fin_row` (§799).
    #[allow(clippy::too_many_lines)]
    fn fin_col(&mut self, md: &Mode) -> R<()> {
        let v = self.v;
        let x = |i: usize| md.extra.get(i).map_or(0, |&y| int_of(v, y));
        let l = |i: usize| md.extra.get(i).map(|&y| list_of(v, y)).unwrap_or_default();
        let (col, first, asid) = (usize::try_from(x(1)).unwrap_or(0), x(2), x(7));
        // (§796: `mode=-hmode`, an `\halign`'s entry)
        let valign = md.m == -1;
        let mut prefix = l(3);
        let mut row = l(4);
        let mut adjust = l(5);
        let mut kind = self.cur.chr;
        let mut pre = self.preamble(asid)?;
        // §792
        if col + 1 >= pre.cols.len() && kind < CR_CODE {
            if pre.looping >= 0 {
                // §793: the preamble grows periodically
                let k = usize::try_from(pre.looping).unwrap_or(0);
                let c = pre.cols[k.min(pre.cols.len() - 1)].clone();
                pre.cols.push(c);
                pre.looping += 1;
                let p = pre.encode(v);
                self.set(&format!("align:{asid}"), p, true);
            } else {
                self.log("error", "Extra alignment tab has been changed to \\cr")?;
                kind = CR_CODE;
            }
        }
        if kind == SPAN_CODE && self.level_of(md.lid).is_some() {
            // §791: the entry goes on into the next column, in the same
            // list and the same group (no `unsave`, no `pop_nest`)
            let omit = self.next_col(asid, col + 1)?;
            let extra = vec![
                v.str("cell"),
                v.int(i64::try_from(col + 1).unwrap_or(0)),
                v.int(first),
                v.list(prefix),
                v.list(row),
                v.list(adjust),
                v.int(i64::from(omit)),
                v.int(asid),
            ];
            if let Some(l) = self.level_of(md.lid) {
                l.extra = extra;
            }
            return Ok(());
        }
        let (items, _) = self.list_items(md.lid)?;
        prefix.extend(items);
        // the entry's level closes (its items read above) and the next
        // column's opens (§791: `unsave`, `init_span`), then the next
        // column's first token is read (its `\aftergroup` tokens first)
        let next = |r: &mut Self, extra: Vec<ValueId>| -> R<()> {
            r.pop_level();
            r.push_entry(valign, extra)?;
            let omit = r.next_col(asid, col + 1)?;
            r.set_cell_omit(omit);
            Ok(())
        };
        if kind == SPAN_CODE {
            // (an entry whose list is not this run's: its items go on in
            // a level of their own)
            let extra = vec![
                v.str("cell"),
                v.int(i64::try_from(col + 1).unwrap_or(0)),
                v.int(first),
                v.list(prefix),
                v.list(row),
                v.list(adjust),
                v.int(0),
                v.int(asid),
            ];
            return next(self, extra);
        }
        // §796
        let mut side = Side::default();
        let list: List = prefix
            .iter()
            .filter_map(|&y| nodes::decode(v, y, &mut side))
            .collect();
        let view = self.font_view(&list)?;
        let pp = self.pack_params(!valign)?;
        let span = u16::try_from(i64::try_from(col).unwrap_or(0) - first).unwrap_or(0);
        let mut rec = AlignColumn::default();
        let (u, adj) = pack_entry(list, !valign, span, &mut rec, &view, &pp);
        row.push(nodes::encode(v, &Node::Unset(Box::new(u)), &side));
        let g = pre.cols.get(col).map_or(Glue::ZERO, |c| c.2);
        row.push(nodes::encode(v, &tab_glue(g), &side));
        for a in &adj {
            adjust.push(nodes::encode(v, a, &side));
        }
        if kind >= CR_CODE {
            // §799 fin_row
            let mut s2 = Side::default();
            let rl: List = row
                .iter()
                .filter_map(|&y| nodes::decode(v, y, &mut s2))
                .collect();
            let view = self.font_view(&rl)?;
            let r = pack_row(rl, !valign, &view, &pp);
            let amd = self.close_group(md)?;
            let rv = nodes::encode(v, &Node::Unset(Box::new(r)), &s2);
            if valign {
                // a column of a `\valign`: on the horizontal list, space
                // factor 1000
                self.append(amd.lid, rv);
                self.set_space_factor(&amd, 1000);
            } else {
                self.append_to_vlist(&amd, rv)?;
                for a in adjust {
                    self.append(amd.lid, a);
                }
            }
            return self.every_cr_then_peek();
        }
        let extra = vec![
            v.str("cell"),
            v.int(i64::try_from(col + 1).unwrap_or(0)),
            v.int(i64::try_from(col + 1).unwrap_or(0)),
            v.list(Vec::new()),
            v.list(row),
            v.list(adjust),
            v.int(0),
            v.int(asid),
        ];
        next(self, extra)
    }

    /// §791: the next column's first token, then `init_col`.
    fn next_col(&mut self, asid: i64, col: usize) -> R<bool> {
        self.set_astate(1_000_000);
        // (e-TeX: a protected macro is not expanded here)
        loop {
            self.get_x_or_protected()?;
            self.ck()?;
            if self.cur.cmd != cmd::SPACER {
                break;
            }
        }
        self.init_col(asid, col)
    }

    /// The `}` of `\noalign` (§1133).
    pub(crate) fn noalign_end(&mut self, md: &Mode) -> R<()> {
        self.close_group(md)?;
        self.push_toks(vec![Tok::cs("\u{10FFFE}alignpeek")]);
        Ok(())
    }

    /// A `}` in an entry (§1132): "Missing \cr inserted".
    pub(crate) fn align_right_brace(&mut self, md: &Mode) -> R<()> {
        let v = self.v;
        if md.extra.first().map(|&t| str_of(v, t)).as_deref() == Some("cell") {
            self.back_cur();
            self.back_input(Tok::cs("\u{10FFFE}cr"));
            return self.log("error", "Missing \\cr inserted");
        }
        self.fin_align(md)
    }

    // ------------------------------------------------------- fin_align

    /// `fin_align` (§800–§812).
    pub(crate) fn fin_align(&mut self, md: &Mode) -> R<()> {
        let v = self.v;
        let x = |i: usize| md.extra.get(i).map_or(0, |&y| int_of(v, y));
        let spec = if x(1) == 0 {
            Spec::Exactly(i32::try_from(x(2)).unwrap_or(0))
        } else {
            Spec::Additional(i32::try_from(x(2)).unwrap_or(0))
        };
        let saved = x(3);
        // (§804: `mode=-vmode`, an `\halign`)
        let valign = md.m == -102;
        let pre = self.preamble(md.lid)?;
        let (items, _) = self.list_items(md.lid)?;
        let mut side = Side::default();
        let list: List = items
            .iter()
            .filter_map(|&y| nodes::decode(v, y, &mut side))
            .collect();
        // §801
        let mut cols = vec![AlignColumn::default(); pre.cols.len()];
        for n in &list {
            if let Node::Unset(r) = n {
                let mut c = 0usize;
                for e in &r.list {
                    if let Node::Unset(e) = e {
                        if let Some(col) = cols.get_mut(c) {
                            col.record(e.span_count, if valign { e.height } else { e.width });
                        }
                        c += usize::from(e.span_count) + 1;
                    }
                }
            }
        }
        let mut tabs: Vec<Glue> = std::iter::once(pre.tab0)
            .chain(pre.cols.iter().map(|c| c.2))
            .collect();
        let widths = column_widths(&mut cols, &mut tabs);
        let view = self.font_view(&list)?;
        let pp = self.pack_params(!valign)?;
        let proto = prototype(&widths, &tabs, spec, !valign, &view, &pp).node;
        // §812: the alignment's `aux` goes to the list around it
        let (pd, sf) = if valign {
            (0, self.space_factor(md)?)
        } else {
            (self.prev_depth(md)?, 0)
        };
        let outer = self.close_group(md)?;
        self.rd.aopen = (self.rd.aopen - 1).max(0);
        self.set_astate(saved);
        // §800: in a display the rows are shifted by `\\displayindent`
        let display = x(4) != 0;
        let o = if display {
            self.ipar(Par::displayindent)?
        } else {
            0
        };
        let out = set_alignment(list, &proto, !valign, o, &view);
        if display {
            return self.fin_display_align(&outer, &out, &side, pd);
        }
        for n in &out {
            let y = nodes::encode(v, n, &side);
            self.append(outer.lid, y);
        }
        if valign {
            self.set_space_factor(&outer, sf);
            return Ok(());
        }
        self.set_prev_depth(&outer, pd);
        // §812: `if mode=vmode then build_page`
        if outer.m == 1 {
            self.finish_candidate()?;
        }
        Ok(())
    }

    /// §1206: the end of a display that is an alignment: what follows is
    /// assignments and `$$`; the display's level ends, and the rows go to
    /// the vertical list between the display penalties and skips; then
    /// `resume_after_display` (§1200).
    fn fin_display_align(&mut self, dmd: &Mode, rows: &[Node], side: &Side, pd: i32) -> R<()> {
        let v = self.v;
        self.do_assignments()?;
        if self.cur.cmd == cmd::MATH_SHIFT {
            // §1197
            self.get_x_token();
            self.ck()?;
            if self.cur.cmd != cmd::MATH_SHIFT {
                self.back_cur();
                self.log("error", "Display math should end with $$")?;
            }
        } else {
            self.back_cur();
            self.log("error", "Missing $$ inserted")?;
        }
        let vm = self.display_outer(dmd);
        let vlid = vm.vlid;
        let pen = |r: &mut Self, n: i32| {
            let y = nodes::penalty_node(r.v, n);
            r.append(vlid, y);
        };
        let skip = |r: &mut Self, c: u8, name: &str| -> R<()> {
            let g = r.glue_param(name)?;
            let y = nodes::encode(r.v, &Node::param_glue(c, g), &Side::default());
            r.append(vlid, y);
            Ok(())
        };
        let pre = self.ipar(Par::predisplaypenalty)?;
        pen(self, pre);
        skip(self, 3, "abovedisplayskip")?;
        for n in rows {
            let y = nodes::encode(v, n, side);
            self.append(vlid, y);
        }
        let post = self.ipar(Par::postdisplaypenalty)?;
        pen(self, post);
        skip(self, 4, "belowdisplayskip")?;
        self.set_prev_depth(&vm, pd);
        self.resume_after_display(dmd, &vm)
    }
}
