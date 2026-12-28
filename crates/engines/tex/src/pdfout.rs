//! The exact PDF file (pdfTeX §750–§815) as the link of the line's
//! records (spec-redesign §1, `link`): no node reads the writer's state.
//!
//! - A page is written apart by the node that ships it ([`ship_apart`]:
//!   the box decoded, the fonts, the content stream compressed, as a
//!   record, `phitex_pdf::PageRecord`), on a writer of its own as the
//!   link's stands between two pages ([`base_fold`]), and its key goes
//!   to the line's accumulator ([`XPAGES`]).
//! - A read-time command (`\pdfobj`, `\pdfxform`, `\pdfximage`,
//!   `\pdfannot`, ...) records itself in the same accumulator where it
//!   runs ([`command`]): the writer's step it stands for, kept by the
//!   build ([`Cmd`]), and the key it is known by. What TeX reads back of
//!   it (an object number, `\pdffontobjnum`, a stack's number) is TeX's
//!   own count, as pdfTeX's counters give it: the read-time allocations
//!   before it plus the objects the pages shipped before it made, a fold
//!   of their write sides' allocations over the line ([`ALLOCS`]); no
//!   loop-back, no round.
//! - A page's PDF side ([`PdfPage`]: the content stream, its
//!   compression, the record) and the link run once, after the
//!   loop-backs settle (`final_only`); nothing on that side feeds a
//!   loop-back.
//! - The end node links ([`finish_exact`]): one writer state from the
//!   start, every record of the line put on it in order (a page by
//!   `PdfState::replay_page`, its objects numbered as pdfTeX numbers
//!   them; shipped again where the replay cannot give the walk's bytes;
//!   a command's step applied), then the tail and the cross-reference section by
//!   the prefix sums of the chunks' lengths.

use crate::exec::LockWait as _;
use std::collections::{BTreeMap, BTreeSet};

use phitex_defuse::{FxHashMap, FxHashSet};
use std::sync::{Arc, Mutex, OnceLock};

use phitex_defuse::{ValueId, Values};
use phitex_pdf::map::{MapEntry, parse_line, parse_map, parse_map_ps};
use phitex_pdf::{
    Action, ColorStackCmd, DestKind, Expansion, FontSource, Ident, LiteralMode, PdfBytes,
    PdfParams, PdfState, VirtualFont, Whatsit,
};
use phitex_tfm::ScaledFont;
use phitex_typeset::fonts::FontId;
use phitex_typeset::node::{BoxNode, Node};

use crate::fonts::bytes_of;
use crate::nodes::Side;
use crate::run::{R, Run};
use crate::val::{int_of, list_of, str_of};

/// The line's records for the exact writer, in document order: a page,
/// the key of its [`PagePiece`] ([`pieces`]); a read-time command,
/// `["cmd", key, serial]`, with the read-time number of the object it
/// makes after them where TeX read one ([`command`], [`note_read_time`]);
/// a document-level command,
/// `[kind, args...]` ([`doc_op`]). The link puts them on one state in
/// this order ([`finish_exact`]).
pub(crate) const XPAGES: &str = "pdf:xpages";

/// The pages' identities in the file's order, contributed by the link as
/// one list ([`Linked::shown`]).
pub(crate) const SHOWN: &str = "pdf:shown";

/// Record `e` put in the line ([`XPAGES`]) where this run is; a piece's
/// record after one of its page-builder candidates goes after a marker
/// `["cand", piece, candidates passed]`: a page firing at an earlier
/// candidate of the piece is placed (and numbered) before it by the
/// link, as pdfTeX ships it there ([`order_line`]).
pub(crate) fn line_push(r: &mut Run<'_, '_>, e: ValueId) {
    let v = r.v;
    let op = r.cx.op();
    if (op == r.ops.exec || op == r.ops.resume) && r.cand > 0 {
        let pid = i64::from_ne_bytes(r.cx.node().raw().to_ne_bytes());
        let m = v.list(vec![v.str("cand"), v.int(pid), v.int(i64::from(r.cand))]);
        r.contribute(XPAGES, m);
    }
    r.contribute(XPAGES, e);
}

/// The line in pdfTeX's order: a page whose break is at candidate `k`
/// of a piece the piece goes on after ([`PagePiece::brk`]) comes after
/// the piece's records made before it and before those made after it
/// (the record after each marker `["cand", piece, c]` with `c > k`,
/// [`line_push`]), which the line holds before the page (the page's
/// finisher is placed after the whole piece). Nothing is dropped.
///
/// Example: piece P with records a (before its candidates), b (after
/// candidate 0), its page at candidate 0: the line `a, m0, b, page`
/// becomes `a, page, m0, b`.
pub(crate) fn order_line(v: &Values, xpages: &[ValueId]) -> Vec<ValueId> {
    let rs = recs(v, xpages);
    let brks: Vec<(ValueId, i64, i64)> = {
        let m = pieces().locked();
        xpages
            .iter()
            .zip(&rs)
            .filter_map(|(&x, r)| {
                let Rec::Page(k) = *r else { return None };
                let (pid, c) = m
                    .get(&(v.instance(), u64::from_ne_bytes(k.to_ne_bytes())))?
                    .brk?;
                Some((x, pid, c))
            })
            .collect()
    };
    // (one pass: a marker of piece `pid` past candidate `c`, with the
    // record after it, goes after the last page breaking inside `pid` at
    // a candidate below `c` that follows it in the line; the pages of a
    // piece come in the line in the order of their candidates, so moving
    // after each in turn, as the pages are taken, ends there)
    let mut pages_of: FxHashMap<i64, Vec<(usize, i64)>> = FxHashMap::default();
    let pos: FxHashMap<u64, usize> = xpages
        .iter()
        .zip(&rs)
        .enumerate()
        .filter(|(_, (_, r))| matches!(r, Rec::Page(_)))
        .map(|(i, (x, _))| (x.raw(), i))
        .collect();
    for &(page, pid, k) in &brks {
        if let Some(&p) = pos.get(&page.raw()) {
            pages_of.entry(pid).or_default().push((p, k));
        }
    }
    if pages_of.is_empty() {
        return xpages.to_vec();
    }
    // (each record's anchor: the page it goes after, if any)
    let mut anchor: Vec<Option<usize>> = vec![None; xpages.len()];
    let mut i = 0;
    while i < xpages.len() {
        let Rec::Cand(mp, c) = rs[i] else {
            i += 1;
            continue;
        };
        let to = pages_of.get(&mp).and_then(|ps| {
            ps.iter()
                .filter(|&&(p, k)| p > i && k < c)
                .map(|&(p, _)| p)
                .max()
        });
        anchor[i] = to;
        if let Some(n) = rs.get(i + 1)
            && !matches!(n, Rec::Cand(..))
            && to.is_some()
        {
            anchor[i + 1] = to;
            i += 2;
            continue;
        }
        i += 1;
    }
    let mut after: FxHashMap<usize, Vec<ValueId>> = FxHashMap::default();
    for (i, a) in anchor.iter().enumerate() {
        if let Some(p) = a {
            after.entry(*p).or_default().push(xpages[i]);
        }
    }
    let mut line = Vec::with_capacity(xpages.len());
    for (i, &x) in xpages.iter().enumerate() {
        if anchor[i].is_some() {
            continue;
        }
        line.push(x);
        if let Some(m) = after.remove(&i) {
            line.extend(m);
        }
    }
    line
}

/// A line record for a trace: a page's number, the node that shipped
/// it and its break; a command's node; a marker; another record as it is.
pub(crate) fn line_show(v: &Values, x: ValueId) -> String {
    if let Some(k) = v.as_int(x) {
        let m = pieces().locked();
        return match m.get(&(v.instance(), u64::from_ne_bytes(k.to_ne_bytes()))) {
            Some(pc) => format!(
                "page {} node {} brk {:?}",
                pc.pj,
                pc.node.cast_unsigned(),
                pc.brk.map(|(p, c)| (p.cast_unsigned(), c))
            ),
            None => "page ?".to_owned(),
        };
    }
    if let [Rec::Cand(p, c)] = recs(v, &[x])[..] {
        return format!("marker piece {} cand {c}", p.cast_unsigned());
    }
    let xs = list_of(v, x);
    if xs.first().map(|&k| str_of(v, k)).as_deref() == Some("cmd") {
        let serial = xs
            .get(2)
            .map_or(0, |&s| u64::from_ne_bytes(int_of(v, s).to_ne_bytes()));
        return format!("cmd serial {serial}");
    }
    v.render(x).chars().take(80).collect()
}

/// A line marker's piece and candidates passed ([`line_push`]).
/// A line record as the link reads it: a page's key, a command's
/// serial, a marker `["cand", piece, c]`, a font load's font.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Rec {
    Page(i64),
    Cmd(u64),
    Cand(i64, i64),
    FontLoad(i64),
    Other,
}

fn rec_of(v: &Values, x: ValueId, tags: &[ValueId; 3]) -> Rec {
    if let Some(k) = v.as_int(x) {
        return Rec::Page(k);
    }
    v.with_list(x, |xs| match *xs {
        [k, _, s] | [k, _, s, _] if k == tags[0] => {
            Rec::Cmd(u64::from_ne_bytes(int_of(v, s).to_ne_bytes()))
        }
        [k, p, c] if k == tags[1] => Rec::Cand(int_of(v, p), int_of(v, c)),
        [k, _, _, f] if k == tags[2] => Rec::FontLoad(int_of(v, f)),
        _ => Rec::Other,
    })
    .unwrap_or(Rec::Other)
}

/// The line's records read ([`Rec`]), each decoded once while the line
/// holds it (records are values: the same id, the same record).
pub(crate) fn recs(v: &Values, xs: &[ValueId]) -> Vec<Rec> {
    type Memo = (u64, FxHashMap<ValueId, Rec>);
    static M: OnceLock<Mutex<Memo>> = OnceLock::new();
    let mut g = M
        .get_or_init(|| Mutex::new((0, FxHashMap::default())))
        .locked();
    if g.0 != v.epoch() {
        g.1.clear();
        g.0 = v.epoch();
    }
    let tags = [v.str("cmd"), v.str("cand"), v.str("fontload")];
    let out: Vec<Rec> = xs
        .iter()
        .map(|&x| *g.1.entry(x).or_insert_with(|| rec_of(v, x, &tags)))
        .collect();
    if g.1.len() > 2 * xs.len() + 1024 {
        g.1 = xs.iter().copied().zip(out.iter().copied()).collect();
    }
    out
}

/// The writer's parameters a step reads as it writes (the compression,
/// the digits, the version, the PK resolution: pdfTeX fixes them at the
/// first write, §792), as TeX has them where the step runs.
pub(crate) type WParams = [i32; 6];

/// The writer's parameters where this run is.
pub(crate) fn writer_params(r: &mut Run<'_, '_>) -> R<WParams> {
    let mut ps = [0; 6];
    for (p, n) in ps.iter_mut().zip([
        "pdfcompresslevel",
        "pdfobjcompresslevel",
        "pdfdecimaldigits",
        "pdfminorversion",
        "pdfmajorversion",
        "pdfpkresolution",
    ]) {
        *p = r.param(n)?;
    }
    Ok(ps)
}

/// The writer's parameters `ps` on `st`.
fn set_writer_params(st: &mut PdfState, ps: WParams) {
    let pm = st.params_mut();
    pm.compress_level = ps[0].clamp(0, 9);
    pm.obj_compress_level = ps[1];
    pm.decimal_digits = ps[2];
    pm.minor_version = ps[3];
    pm.major_version = ps[4];
    pm.pk_resolution = ps[5];
}

/// What the link gave a read-time command: the numbers TeX reads back
/// (an object's, a font's, a stack's), and the writer's error.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CmdOut {
    pub nums: Vec<i64>,
    pub err: Option<String>,
}

impl CmdOut {
    /// One number, no error.
    pub(crate) fn num(n: impl TryInto<i64>) -> CmdOut {
        CmdOut {
            nums: vec![n.try_into().unwrap_or(0)],
            err: None,
        }
    }

    /// Nothing but an error, if any.
    pub(crate) fn err(e: Option<impl std::fmt::Display>) -> CmdOut {
        CmdOut {
            nums: Vec::new(),
            err: e.map(|e| e.to_string()),
        }
    }

    /// The `i`-th number.
    pub(crate) fn at(&self, i: usize) -> Option<i64> {
        self.nums.get(i).copied()
    }

    fn value(&self, v: &Values) -> ValueId {
        v.list(vec![
            v.list(self.nums.iter().map(|&n| v.int(n)).collect()),
            self.err.as_deref().map_or(ValueId::UNIT, |e| v.str(e)),
        ])
    }
}

mod save;
pub(crate) mod step;
pub(crate) use save::{CmdRec, StepRec, cmd_again, cmd_rec, cmds_put, load_link, save_link};
use step::Step;

/// A read-time command as the build keeps it for the link ([`command`]):
/// its step, the fonts it names, the writer's parameters where it ran.
pub(crate) struct Cmd {
    step: Step,
    fonts: Fonts,
    wparams: WParams,
    /// What the command is apart from its fonts (its node, its place
    /// among the node's commands, its input, its parameters): with the
    /// fonts, the key its serial is the hash of ([`remember_cmd`]).
    words: Box<[u64]>,
    /// The node that ran it (for the link's trace).
    node: u64,
    /// The value it was made of, a package load's alone (its run may be
    /// kept, `crate::pkgmemo`).
    input: Option<ValueId>,
}

/// A read-time allocation `n` of the command in progress: the number
/// TeX read back for the object its writer command makes (the first
/// allocation after the command was recorded, [`Run::pdf_cmd`]), put in
/// the command's record on the line, `["cmd", key, serial, n]`: the link
/// reads it there, through the engine, and a run made again that
/// numbers it otherwise re-asks the link.
pub(crate) fn note_read_time(r: &mut Run<'_, '_>, n: i64) {
    let serial = std::mem::take(&mut r.pdf_cmd);
    if serial == 0 {
        return;
    }
    let v = r.v;
    let (f, cmd) = (v.field(XPAGES), v.str("cmd"));
    let s = v.int(i64::from_ne_bytes(serial.to_ne_bytes()));
    let at = r.contribs.iter().rposition(|&(g, x)| {
        g == f
            && v.with_list(x, |xs| matches!(*xs, [k, _, t] if k == cmd && t == s))
                .unwrap_or(false)
    });
    if let Some(i) = at {
        let key = v
            .with_list(r.contribs[i].1, |xs| xs[1])
            .unwrap_or(ValueId::UNIT);
        r.contribs[i].1 = v.list(vec![cmd, key, s, v.int(n)]);
        if r.ops.stream.load(std::sync::atomic::Ordering::Relaxed) {
            r.ops.stream_objs.locked().numbered(int_of(v, key), n);
        }
    }
}

/// The build's read-time commands by serial ([`crate::run::Ops::pdf_cmds`]).
pub(crate) type CmdMemo = Mutex<FxHashMap<u64, Arc<Cmd>>>;

/// Command `c` under its serial, `serial` unless another command holds
/// that (the hash of its key, [`Cmd::words`] and its fonts: a run made
/// again makes the same command, and the same serial): then the next
/// free one of the serials its hash probes on to. The serial it is
/// under.
fn remember_cmd(cmds: &CmdMemo, mut serial: u64, c: Cmd) -> u64 {
    let mut m = cmds.locked();
    loop {
        match m.get(&serial) {
            Some(o) if o.words != c.words || !o.fonts.same_as(&c.fonts) => {
                serial = phitex_defuse::hash_words(serial, &[1]);
            }
            _ => {
                m.insert(serial, Arc::new(c));
                return serial;
            }
        }
    }
}

/// One page as the exact writer ships it, made by the page's own step
/// with nothing read from another page's: the box, the parameters
/// `\shipout` read, the whatsits' data, the fonts. The link puts it on
/// its writer in the line's order ([`finish_exact`]); the node that
/// shipped it has already written it once, apart, so that the link finds
/// its content stream compressed.
pub(crate) struct PagePiece {
    /// What it is made of (by the values' identities) but its fonts, its
    /// date and its jobname: with those, the key its key is the hash of
    /// ([`keep_piece`]).
    words: Box<[u64]>,
    /// The writer's parameters where it was shipped ([`WParams`]).
    wparams: WParams,
    params: Vec<ValueId>,
    margins: [i32; 3],
    whats: PageWhats,
    /// The page's value (the `pages` entry, `crate::pages`'s `ship_out`):
    /// what its whatsits' values are in ([`PageWhats`]).
    page: ValueId,
    fonts: Fonts,
    /// The page's box, its sealed lines shallow (`crate::pages::seal`),
    /// and their stand-ins (by `LAZY + k`): filled in for its writer
    /// ([`with_page_box`]).
    bx: Mutex<PageBox>,
    lazy: Vec<ValueId>,
    /// Its sealed lines' whatsits' handles (`crate::nodes::sealed_bases`).
    bases: Vec<(u32, u32, u32)>,
    /// The pieces its sealed lines are in (sorted).
    pieces: Vec<i64>,
    /// Where its sealed lines' units are: the finisher's window (after
    /// which node, to which piece) and each unit's place in it, by piece
    /// (`crate::pages::Sealing::places`).
    places: Option<crate::pages::Places>,
    /// What the writer it is written on starts from ([`base_fold`]).
    base_in: BaseIn,
    /// The page's index in the page chain (for traces).
    pj: i64,
    /// The node that shipped it, for the link's errors ([`Linked`]).
    node: i64,
    /// Its break inside a piece that goes on after it (`[piece,
    /// candidate]`), for the line's order ([`order_line`]).
    brk: Option<(i64, i64)>,
    /// The value store of the build that shipped it ([`prune_pieces`]).
    inst: u64,
}

/// By the store's instance and the page's key: a key is a hash of the
/// page's values' stable ids (`Values::stable_raw`), the same in two
/// stores of one process that hold the same page (a graph loaded beside
/// the build it was saved from), whose pages are each store's own.
type PieceMemo = Mutex<FxHashMap<(u64, u64), Arc<PagePiece>>>;

/// A page's box ([`PagePiece::bx`]) and, where its sealed lines are
/// filled in, the units they were read from ([`lines_key`]) and what the
/// filling replaced
/// (`crate::nodes::fill_sealed`), while it is filled ([`with_page_box`]).
struct PageBox {
    bx: BoxNode,
    filled: Option<Lines>,
    saved: Vec<(
        usize,
        phitex_typeset::glue::GlueSet,
        phitex_typeset::node::List,
    )>,
}

impl PageBox {
    /// The box as its shape again (the stand-ins put back).
    fn unfill(&mut self) {
        if self.saved.is_empty() {
            self.filled = None;
            return;
        }
        let mut saved: std::collections::VecDeque<_> = std::mem::take(&mut self.saved).into();
        crate::nodes::unfill_sealed(&mut self.bx.list, &mut 0, &mut saved);
        self.filled = None;
    }
}

/// A page as its PDF side wrote it, for the link to place, and the fonts
/// used on the state it was written on, and the objects numbered before
/// its own ([`write_page_with`]).
type Made = (phitex_pdf::PageRecord, BTreeSet<FontId>, usize);

/// The pages written, by their piece's key, with the sealed lines each
/// was written with (their boxes as their pieces made them,
/// `crate::pages::seal`): the piece is the page's shape, the lines what
/// it holds besides. One a piece, the last asked: a piece whose lines
/// moved is written again, and its earlier record (its content bytes)
/// is dropped then, not kept to the next collection beside every other
/// version (the `TikZ` manual's pages, written as they shipped for the
/// viewer at each pass).
/// With each, the identity its glyphs are kept by (value store, page in
/// the link, `crate::origins`), dropped with the record: a page's
/// glyphs of lines it no longer has were kept beside every other version
/// before (the `TikZ` manual's viewer: 0.9 GB at -j16, 900 s).
/// By the store's instance and the page's key, as [`PieceMemo`].
type RecordMemo = Mutex<FxHashMap<(u64, u64), (Lines, Arc<OnceLock<Made>>, Option<(u64, u64)>)>>;

/// The glyphs kept of records dropped ([`RecordMemo`]).
fn forget_glyphs(gone: impl IntoIterator<Item = Option<(u64, u64)>>) {
    for (inst, id) in gone.into_iter().flatten() {
        crate::origins::forget(inst, id);
    }
}

fn records() -> &'static RecordMemo {
    static P: OnceLock<RecordMemo> = OnceLock::new();
    P.get_or_init(|| Mutex::new(FxHashMap::default()))
}

/// The items of the pieces a page's sealed lines are in, by piece
/// ([`lines_key`]): what its lines are a function of.
type Lines = Arc<[(i64, ValueId)]>;

/// [`Lines`] of page `pc` (`units`, by piece); `None` where one is not
/// found.
fn lines_key(pc: &PagePiece, units: &FxHashMap<i64, ValueId>) -> Option<Lines> {
    pc.pieces
        .iter()
        .map(|&p| Some((p, *units.get(&p)?)))
        .collect()
}

/// A page's identity in the link (`Linked::shown`): its record `x` in
/// the line and its sealed lines' units `h` (also the key its glyphs are
/// kept by, `crate::origins`).
pub(crate) fn shown_id(v: &Values, x: ValueId, h: Option<&Lines>) -> u64 {
    // (by the values' places in the store, not their ids: a graph loaded
    // into another store of the process (or one of another base) names
    // the same pages by the same identities, the glyphs it saved with
    // them found by the link's next writing, `crate::origins::load_kept`;
    // by the ids, every page an edit after a load left had none)
    let x = v.stable_raw(x);
    match h {
        Some(h) => phitex_defuse::hash_words(
            x,
            &h.iter()
                .flat_map(|&(p, u)| [p.cast_unsigned(), v.stable_raw(u)])
                .collect::<Vec<u64>>(),
        ),
        None => x,
    }
}

/// `f` of page `pc`'s box with its sealed lines filled in
/// ([`crate::nodes::fill_sealed`], `line` giving a line's box as its
/// piece made it from the units `h`, [`lines_key`]), the box
/// filled in place (no copy of the page) and put back after
/// ([`PageBox`]); `None` where a line is not found.
fn with_page_box<T>(
    v: &Values,
    pc: &PagePiece,
    h: &Lines,
    line: &mut dyn FnMut(&crate::nodes::Sealed) -> Option<ValueId>,
    f: impl FnOnce(&BoxNode) -> T,
) -> Option<T> {
    let mut g = pc.bx.locked();
    if pc.lazy.is_empty() || g.filled.as_ref() == Some(h) {
        return Some(f(&g.bx));
    }
    g.unfill();
    // (its lines' lists as their runs made them, where kept: not
    // decoded again, `crate::nodes::take_made`)
    let take = crate::nodes::TAKE_MADE.with(|c| c.replace(true));
    let mut saved = Vec::new();
    let ok = crate::nodes::fill_sealed(
        v,
        &mut g.bx.list,
        &pc.lazy,
        &pc.bases,
        line,
        &mut 0,
        &mut saved,
    );
    crate::nodes::TAKE_MADE.with(|c| c.set(take));
    g.saved = saved;
    if !ok {
        g.unfill();
        return None;
    }
    g.filled = Some(h.clone());
    let r = f(&g.bx);
    // (the stand-ins put back once written: the record is kept by its
    // lines, [`record_of`], so the page is written again only for other
    // lines, or for its glyphs; kept filled, every page streamed to a
    // viewer held its lines' lists to the end, 1.6 GB of the `TikZ`
    // manual's at -j16)
    g.unfill();
    Some(r)
}

/// The record of page `pc` (key `key`), its sealed lines' units `h`
/// ([`lines_key`], `line` giving the lines), made once, by whichever asks
/// first ([`write_page_with`]).
fn record_of(
    v: &Values,
    key: u64,
    pc: &PagePiece,
    h: &Lines,
    line: &mut dyn FnMut(&crate::nodes::Sealed) -> Option<ValueId>,
    glyphs: Option<u64>,
) -> Arc<OnceLock<Made>> {
    let inst = v.instance();
    let mut gone = Vec::new();
    let m = {
        let mut all = records().locked();
        // (the records of builds gone: dropped wholesale past a bound,
        // made again where asked)
        if all.len() > 1 << 14 {
            gone.extend(all.drain().map(|(_, e)| e.2));
        }
        let e = all
            .entry((inst, key))
            .or_insert_with(|| (h.clone(), Arc::default(), None));
        if e.0 != *h {
            gone.push(e.2.take());
            *e = (h.clone(), Arc::default(), None);
        }
        if let Some(id) = glyphs
            && e.2 != Some((inst, id))
        {
            gone.push(e.2.replace((inst, id)));
        }
        e.1.clone()
    };
    forget_glyphs(gone);
    // (origins on: the page's glyphs as the writer shows them, kept by
    // its identity in the link, `crate::origins`)
    let tapped = |bx: &BoxNode| {
        let (made, g) = write_page_with(v, pc, bx, glyphs.is_some());
        if let (Some(id), Some(g)) = (glyphs, g) {
            crate::origins::keep(inst, id, g);
        }
        made
    };
    m.get_or_init(|| {
        with_page_box(v, pc, h, line, tapped).unwrap_or_else(|| tapped(&pc.bx.locked().bx))
    });
    // (its record made before without them: written again for them)
    if let Some(id) = glyphs
        && !crate::origins::has(inst, id)
    {
        let again = |bx: &BoxNode| {
            if let (_, Some(g)) = write_page_with(v, pc, bx, true) {
                crate::origins::keep(inst, id, g);
            }
        };
        if with_page_box(v, pc, h, line, again).is_none() {
            again(&pc.bx.locked().bx);
        }
    }
    m
}

/// Whether the record of page `key` with lines `h` is made
/// ([`record_of`]'s memo).
fn record_made(v: &Values, key: u64, h: &Lines) -> bool {
    records()
        .locked()
        .get(&(v.instance(), key))
        .is_some_and(|(l, m, _)| l == h && m.get().is_some())
}

/// The pages by key: a pure function's memo.
fn pieces() -> &'static PieceMemo {
    static P: OnceLock<PieceMemo> = OnceLock::new();
    P.get_or_init(|| Mutex::new(FxHashMap::default()))
}

/// A document-level command (`\pdfinfo`, `\pdfcatalog`, `\pdfnames`,
/// `\pdftrailer`, `\pdftrailerid`): kept in the line's accumulator
/// ([`XPAGES`]) where it ran, and applied by the link there. True when
/// it was kept (the caller does nothing more).
pub(crate) fn doc_op(r: &mut Run<'_, '_>, kind: &str, args: &[ValueId]) -> R<bool> {
    if r.param("pdfoutput")? <= 0 {
        return Ok(false);
    }
    let v = r.v;
    let mut xs = vec![v.str(kind)];
    xs.extend_from_slice(args);
    // (`PHITEX_DOCOP_TRACE=1`, observe: each document-level command, the
    // node that ran it and its text)
    if crate::exec::obs_flag!("PHITEX_DOCOP_TRACE") {
        eprintln!(
            "docop-trace: {kind} in node {} (op {:?}, speculative {}): {}",
            r.cx.node().raw(),
            r.cx.op(),
            r.cx.is_speculative(),
            args.iter()
                .map(|&a| v.render(a).chars().take(300).collect::<String>())
                .collect::<Vec<_>>()
                .join(" | ")
        );
    }
    // (the writer's parameters where it runs: one that writes now, an
    // open action's object, fixes the file's version and compression
    // with them, §792, as a command's step does)
    let wp = writer_params(r)?;
    let mut w = vec![v.str(DOC_WP)];
    w.extend(wp.iter().map(|&p| v.int(i64::from(p))));
    xs.push(v.list(w));
    line_push(r, v.list(xs));
    Ok(true)
}

/// The tag of a document-level command's writer parameters, its record's
/// last element ([`doc_op`]).
const DOC_WP: &str = "wp";

/// The writer's parameters a document-level command's record carries
/// ([`doc_op`]).
fn doc_op_params(v: &Values, e: ValueId) -> Option<WParams> {
    let xs = list_of(v, *list_of(v, e).last()?);
    if xs.first().map(|&k| str_of(v, k)).as_deref() != Some(DOC_WP) {
        return None;
    }
    let mut ps = [0; 6];
    for (p, &x) in ps.iter_mut().zip(xs.get(1..)?) {
        *p = i32::try_from(int_of(v, x)).unwrap_or(0);
    }
    Some(ps)
}

/// A document-level command kept by [`doc_op`], applied to `st`.
fn apply_doc_op(v: &Values, st: &mut PdfState, e: ValueId) {
    let xs = list_of(v, e);
    let text = |k: usize| {
        xs.get(k)
            .map(|&t| bytes_of(&str_of(v, t)))
            .unwrap_or_default()
    };
    match xs.first().map(|&k| str_of(v, k)).as_deref() {
        Some("info") => st.info(&text(1)),
        Some("names") => st.names(&text(1)),
        Some("trailer") => st.trailer(&text(1)),
        Some("trailerid") => st.trailer_id(&text(1)),
        Some("catalog") => {
            let a = xs
                .get(2)
                .copied()
                .filter(|&x| x != ValueId::UNIT)
                .and_then(|x| action(v, x));
            // (the step's run logged nothing: the error is the fold's)
            let _ = st.catalog(&text(1), a.as_ref());
        }
        _ => {}
    }
}

/// `pdftex_banner` of the oracle's pdfTeX.
pub(crate) const BANNER: &str = "This is pdfTeX, Version 3.141592653-2.6-1.40.29 (TeX Live 2026/Arch Linux) kpathsea version 6.4.2";

/// A font map by TFM name.
type Map = phitex_pdf::map::MapIndex;

/// A pure function's memo by a value's id, computed once: a key's
/// first caller computes it, concurrent callers of the same key wait for
/// that result instead of computing it again (every page step asks for
/// `pdftex.map` at once in a cold build).
type Once<V, K = u64> = Mutex<FxHashMap<K, Arc<OnceLock<V>>>>;

/// The memo's value for `key`, `f` run only by the key's first caller.
fn once<V: Clone, K: std::hash::Hash + Eq>(m: &Once<V, K>, key: K, f: impl FnOnce() -> V) -> V {
    let cell = m.locked().entry(key).or_default().clone();
    cell.get_or_init(f).clone()
}

type MapCache = Once<Arc<Map>>;

/// Parsed map files: a pure function's memo by the file's value.
fn maps() -> &'static MapCache {
    static C: OnceLock<MapCache> = OnceLock::new();
    C.get_or_init(|| Mutex::new(FxHashMap::default()))
}

/// What the fold carries beside the writer: the whatsits of the forms'
/// boxes (`\pdfxform`), by the handles their boxes were given (from
/// [`FORM_HANDLES`] up), and the fonts those boxes use.
#[derive(Clone, Default, PartialEq)]
pub(crate) struct Forms {
    pub whats: BTreeMap<u32, Whatsit>,
    pub fonts: BTreeSet<u32>,
}

/// The first handle of a form's whatsits: a page's are below.
pub(crate) const FORM_HANDLES: u32 = 0x8000_0000;

impl Forms {
    /// The next free handle.
    pub(crate) fn next_handle(&self) -> u32 {
        self.whats
            .last_key_value()
            .map_or(FORM_HANDLES, |(&k, _)| k + 1)
    }
}

/// A writer state with its forms: a page is written apart on one
/// ([`bases`]).
#[derive(Clone)]
pub(crate) struct Fold {
    st: PdfState,
    forms: Forms,
}

type TailMemo = Mutex<FxHashMap<u128, Arc<phitex_pdf::Tail>>>;

/// The end of the file's objects by the final state's digest
/// ([`finish_exact`]): a pure function's memo.
fn tails() -> &'static TailMemo {
    static T: OnceLock<TailMemo> = OnceLock::new();
    T.get_or_init(|| Mutex::new(FxHashMap::default()))
}

/// The fonts as pdfTeX numbers them, a fold over the line (spec-final
/// A3): every font load is a record where it ran (`fontload`,
/// [`font_load`]: the text's, an output routine's), numbered in turn; a
/// page's virtual fonts' local fonts, which its step knows by name and
/// size only, are resolved where the walk reads them in (`do_vf`, in
/// the record's order of its walk: [`PageRecord::font_loads`]) against
/// the fonts loaded so far (`tfm_lookup`), else numbered as new ones
/// (`read_font_info`); `pdftexspace` where a faked space first needs
/// it. A text font loaded after a local font of its name and size is
/// that font in pdfTeX (§1260 finds it): it takes its number.
///
/// Example: fonts 1 and 2 loaded, then a page whose virtual font 2 has
/// the local font `cmr10` at 10pt (none so far) and whose walk needs the
/// space font, then `\font\x=cmr10`: pdfTeX's numbers 1, 2, 3 for the
/// local font, 4 for the space font, and the text's `cmr10` is 3.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct FontNums {
    /// The numbers given so far.
    next: FontId,
    /// The fonts numbered, in their numbers' order: name, size, the id
    /// the writer knows it by, whether a virtual font loaded it.
    known: Vec<(Arc<str>, i32, FontId, bool)>,
    /// Ids numbered (a writer's id, or one a load named).
    done: BTreeSet<FontId>,
    /// The numbers where they differ from the ids.
    map: BTreeMap<FontId, FontId>,
    /// The local fonts this fold gave ids ([`LINK_LOCALS`] on).
    locals: FontId,
    /// The local fonts made anew ([`Fresh`]), by their path.
    fresh: BTreeMap<(FontId, Vec<usize>), FontId>,
}

impl FontNums {
    fn put(&mut self, id: FontId, name: &str, size: i32, local: bool) {
        if self.done.insert(id) {
            self.next += 1;
            if id != self.next {
                self.map.insert(id, self.next);
            }
            // (`PHITEX_FONTNUM_TRACE`, observe: each number as it is given)
            if crate::exec::obs_flag!("PHITEX_FONTNUM_TRACE") {
                eprintln!("fontnum {} {name} {size} local={local}", self.next);
            }
            self.known.push((Arc::from(name), size, id, local));
        }
    }

    /// The fonts a format brought, by key, numbered from 1 in the order
    /// it loaded them.
    fn seed(&mut self, fonts: &[(FontId, String, i32)]) {
        for (k, n, sz) in fonts {
            self.put(*k, n, *sz, false);
        }
    }

    /// A `fontload` record: font `id` of `name` at `size`.
    fn load(&mut self, id: FontId, name: &str, size: i32) {
        if self.done.contains(&id) {
            return;
        }
        let local = self
            .known
            .iter()
            .find(|k| k.3 && &*k.0 == name && k.1 == size)
            .map(|k| k.2);
        match local {
            Some(d) => {
                let n = self.tag(d);
                self.done.insert(id);
                if id != n {
                    self.map.insert(id, n);
                }
            }
            None => self.put(id, name, size, false),
        }
    }

    /// Virtual font `f`'s local fonts where it is read in (`do_vf`,
    /// `vf_def_font`): each the font of its name and size, else a new
    /// one, or one made anew ([`Fresh`]); an expandable virtual font's
    /// expanded at its limits (`set_expand_params`), stretch's first.
    fn vf_locals(&mut self, fonts: &Fonts, f: FontId, fwd: &mut FxHashMap<FontId, FontId>) {
        let Some(x) = fonts.vfs.get(&f) else {
            return;
        };
        let exp = fonts.vf_exp.get(&f).copied();
        for &(_, g) in &x.fonts {
            if let Some((n, sz, fresh)) = fonts.local(g)
                && !fwd.contains_key(&g)
            {
                let d = match fresh {
                    Some(key) => {
                        if let Some(&d) = self.fresh.get(key) {
                            d
                        } else {
                            let id = LINK_LOCALS + self.locals;
                            self.locals += 1;
                            self.put(id, n, sz, true);
                            self.fresh.insert(key.clone(), id);
                            id
                        }
                    }
                    None => self.local(n, sz),
                };
                fwd.insert(g, d);
            }
            if let Some((st, sh)) = exp
                && let Some((n, sz)) = fonts.name_size(g)
            {
                if st > 0 {
                    self.local(&crate::fonts::expanded_name(&n, st), sz);
                }
                if sh > 0 {
                    self.local(&crate::fonts::expanded_name(&n, -sh), sz);
                }
            }
        }
    }

    /// A virtual font's local font `name` at `size`: the font loaded so
    /// far of that name and size, else a new one; the writer's id.
    fn local(&mut self, name: &str, size: i32) -> FontId {
        if let Some(k) = self.known.iter().find(|k| &*k.0 == name && k.1 == size) {
            return k.2;
        }
        let id = LINK_LOCALS + self.locals;
        self.locals += 1;
        self.put(id, name, size, true);
        id
    }

    /// The fonts loaded after the last record, by key in the order of
    /// their loads (none but a load without its record).
    fn end(&mut self, order: &[FontId]) {
        for &f in order {
            if !self.done.contains(&f) {
                self.put(f, "", 0, false);
            }
        }
    }

    /// Font `id`'s number.
    fn tag(&self, id: FontId) -> FontId {
        self.map.get(&id).copied().unwrap_or(id)
    }

    /// The local fonts of a step's fonts resolved: by its record's walk
    /// (`loads`, [`PageRecord::font_loads`]), else every virtual font's
    /// in order (a command, written by the link). The step's handle →
    /// the writer's id.
    fn resolve(
        &mut self,
        fonts: &Fonts,
        loads: Option<Vec<(bool, FontId)>>,
    ) -> FxHashMap<FontId, FontId> {
        let mut fwd = FxHashMap::default();
        let loads = loads.unwrap_or_else(|| {
            // (in the order of the fonts' numbers: their keys say nothing
            // of it)
            let mut vfs: Vec<FontId> = fonts.vfs.keys().copied().collect();
            vfs.sort_unstable_by_key(|&f| (self.tag(f), f));
            vfs.into_iter().map(|f| (true, f)).collect()
        });
        for (vf, f) in loads {
            if vf {
                // (an expanded virtual font: its base read in first,
                // `auto_expand_vf`)
                if let Some(&b) = fonts.vf_base.get(&f) {
                    self.vf_locals(fonts, b, &mut fwd);
                }
                self.vf_locals(fonts, f, &mut fwd);
            } else if f == SPACE_FONT {
                self.put(SPACE_FONT, "pdftexspace", 0, false);
            }
        }
        fwd
    }
}

/// A step's fonts as the link's writer asks for them: by the writer's
/// ids (a local font's handle mapped, [`FontNums::resolve`]), named as
/// pdfTeX numbers them ([`FontNums`]).
struct Mapped<'a> {
    fonts: &'a Fonts,
    nums: &'a FontNums,
    fwd: &'a FxHashMap<FontId, FontId>,
    back: FxHashMap<FontId, FontId>,
}

impl<'a> Mapped<'a> {
    fn new(fonts: &'a Fonts, nums: &'a FontNums, fwd: &'a FxHashMap<FontId, FontId>) -> Self {
        Mapped {
            fonts,
            nums,
            fwd,
            back: fwd.iter().map(|(&a, &b)| (b, a)).collect(),
        }
    }

    fn step(&self, f: FontId) -> FontId {
        self.back.get(&f).copied().unwrap_or(f)
    }

    fn doc(&self, f: FontId) -> FontId {
        self.fwd.get(&f).copied().unwrap_or(f)
    }
}

impl FontSource for Mapped<'_> {
    fn metrics(&self, f: FontId) -> &ScaledFont {
        self.fonts.metrics(self.step(f))
    }
    fn name(&self, f: FontId) -> &[u8] {
        self.fonts.name(self.step(f))
    }
    fn map_entry(&self, f: FontId) -> Option<MapEntry> {
        self.fonts.map_entry(self.step(f))
    }
    fn font_file(&self, f: FontId) -> Option<Vec<u8>> {
        self.fonts.font_file(self.step(f))
    }
    fn encoding_file(&self, f: FontId) -> Option<Vec<u8>> {
        self.fonts.encoding_file(self.step(f))
    }
    fn file(&self, name: &[u8]) -> Option<Vec<u8>> {
        self.fonts.file(name)
    }
    fn font_file_shared(&self, f: FontId) -> Option<Arc<[u8]>> {
        self.fonts.font_file_shared(self.step(f))
    }
    fn encoding_file_shared(&self, f: FontId) -> Option<Arc<[u8]>> {
        self.fonts.encoding_file_shared(self.step(f))
    }
    fn file_shared(&self, name: &[u8]) -> Option<Arc<[u8]>> {
        self.fonts.file_shared(name)
    }
    fn metrics_hash(&self, f: FontId) -> u128 {
        self.fonts.metrics_hash(self.step(f))
    }
    fn map_by_ps_name(&self, ps_name: &[u8], slant: i32, extend: i32) -> Option<MapEntry> {
        self.fonts.map_by_ps_name(ps_name, slant, extend)
    }
    fn space_font(&self) -> Option<FontId> {
        self.fonts.space_font()
    }
    fn virtual_font(&self, f: FontId) -> Option<VirtualFont> {
        self.fonts.virtual_font(self.step(f)).map(|mut x| {
            for e in &mut x.fonts {
                e.1 = self.doc(e.1);
            }
            x
        })
    }
    fn expansion(&self, f: FontId) -> Option<Expansion> {
        self.fonts.expansion(self.step(f)).map(|mut x| {
            x.base = self.doc(x.base);
            x
        })
    }
    fn tag(&self, f: FontId) -> Option<FontId> {
        Some(self.nums.tag(f))
    }
}

/// A font load where it runs (spec-final A3): font `id` of `name` at
/// `size`, a record of the line ([`XPAGES`]) the link numbers the fonts
/// by ([`FontNums`]).
/// The font key of a `fontload` record ([`font_load`]), if `x` is one.
pub(crate) fn fontload_key(v: &Values, x: ValueId) -> Option<i64> {
    let xs = list_of(v, x);
    (xs.len() == 4 && str_of(v, xs[0]) == "fontload").then(|| int_of(v, xs[3]))
}

pub(crate) fn font_load(r: &mut Run<'_, '_>, name: &str, size: i32, id: i64) {
    let v = r.v;
    let e = v.list(vec![
        v.str("fontload"),
        v.str(name),
        v.int(i64::from(size)),
        v.int(id),
    ]);
    line_push(r, e);
}

/// What the writer a page is written on starts from ([`BaseIn`]), read
/// where the page ships: the replay places the page where the link's
/// writer's variables are these ([`PdfState::replay_page`]); a page whose
/// are not (a link or a color running across, a form) is shipped again
/// by the link, the same bytes either way. No other node's output is
/// read.
fn base_inputs(r: &mut Run<'_, '_>) -> R<BaseIn> {
    let v = r.v;
    let date = r
        .get_loc(crate::fields::cell::PDFDATE)?
        .map_or_else(|| phitex_pdf::pdf_date(0), |x| str_of(v, x));
    let jobname = r
        .get_loc(crate::fields::cell::JOBNAME)?
        .map(|x| str_of(v, x))
        .unwrap_or_default();
    let g2u = r.get("pdf:glyphtounicode")?;
    let stacks = r.get_loc(crate::fields::cell::PDF_COLORSTACKS)?;
    let maps = r.get_loc(crate::fields::cell::PDF_MAPS)?;
    Ok(BaseIn {
        date,
        jobname,
        g2u,
        stacks,
        maps,
        first: r.first_page(),
    })
}

/// What a page's own writer starts from ([`base_fold`]): the file's date
/// and job name, the glyph-to-unicode table, the color stacks made
/// before the page (`\pdfcolorstackinit`'s, `[page, mode, init]` each),
/// whether it is the first page.
#[derive(Clone)]
pub(crate) struct BaseIn {
    date: String,
    jobname: String,
    g2u: Option<ValueId>,
    stacks: Option<ValueId>,
    /// The `\\pdfmapfile`s and `\\pdfmapline`s read before the page
    /// (`[kind, text]` each, `pdf:maps`): the link's writer has read them
    /// there, its fonts' entries theirs.
    maps: Option<ValueId>,
    first: bool,
}

/// The writer a page is written on apart ([`BaseIn`]): a fresh one for
/// the first page; for a later one, a fresh one that has shipped an
/// empty page, as the link's writer stands between two pages (the header
/// written, the version fixed).
fn base_fold(v: &Values, b: &BaseIn, fonts: &Fonts, params: &[ValueId], wparams: WParams) -> Fold {
    let mut st = fresh(v, b.date.clone(), &b.jobname, b.g2u);
    base_tables(v, b, fonts, &mut st);
    if !b.first {
        set_writer_params(&mut st, wparams);
        page_params(v, st.params_mut(), params);
        let empty = BoxNode::default();
        let mut wh = |_: u32, _: bool| -> Option<Whatsit> { None };
        let _ = st.ship_out_with(&empty, &Fonts::default(), &mut wh);
        let _ = st.flush_chunk();
    }
    Fold {
        st,
        forms: Forms::default(),
    }
}

/// The map files and lines, and the color stacks, read and made before
/// the page `b` is of, on writer `st` ([`base_fold`], a page's file of its
/// own: [`page_alone`]).
fn base_tables(v: &Values, b: &BaseIn, fonts: &Fonts, st: &mut PdfState) {
    // (the map files and lines read before the page, as the link's writer
    // has read them there (`process_map_item`): a font the page loads has
    // their entry, as there; the files from the page's fonts,
    // [`map_line_files`])
    for e in b.maps.map(|x| list_of(v, x)).unwrap_or_default() {
        let ys = list_of(v, e);
        let text = ys
            .get(1)
            .map(|&t| crate::pdfprim::bytes(&str_of(v, t)))
            .unwrap_or_default();
        if ys.first().map(|&k| str_of(v, k)).as_deref() == Some("file") {
            st.map_file(&text, fonts);
        } else {
            st.map_line(&text);
        }
    }
    // (the color stacks made before the page, as the link's writer has
    // them there: their page start colors are the page's bytes)
    for s in b.stacks.map(|x| list_of(v, x)).unwrap_or_default() {
        let xs = list_of(v, s);
        let num = |k: usize| xs.get(k).map_or(0, |&x| int_of(v, x));
        let text = xs
            .get(2)
            .map(|&t| bytes_of(&str_of(v, t)))
            .unwrap_or_default();
        let _ = st.colorstack_init(num(0) != 0, num(1) == 2, &text);
    }
}

/// The fonts of the forms made so far (`pdf:formfonts`, defined by each
/// `\pdfxform`): a page or a form that may ship one names them too.
pub(crate) fn form_fonts(r: &mut Run<'_, '_>) -> R<Vec<u32>> {
    let v = r.v;
    Ok(r.get_loc(crate::fields::cell::PDF_FORMFONTS)?
        .map(|x| list_of(v, x))
        .unwrap_or_default()
        .iter()
        .map(|&f| u32::try_from(int_of(v, f)).unwrap_or(0))
        .collect())
}

/// The files the images made so far ask for where they are written (an
/// included PDF's fonts replaced by the map's, `copyFont` off), found by
/// each `\pdfximage` ([`note_image_files`]): every writer that may write
/// an image (a page shipped, an `\immediate` image) is given them with
/// the map.
pub(crate) fn image_fonts(r: &mut Run<'_, '_>, fonts: &mut Fonts) -> R<()> {
    if crate::exec::obs_flag!("PHITEX_PDF_TRACE") {
        eprintln!("  image fonts for node {}", r.cx.node().raw());
    }
    let mut a = Recording { r, ans: Vec::new() };
    image_fonts_with(&mut a, fonts)?;
    if let Some(rec) = fonts.rec.as_mut() {
        rec.image = true;
        rec.ans.extend(a.ans);
    }
    Ok(())
}

/// [`image_fonts`] of a font step ([`FontAsk`]).
fn image_fonts_with<'v>(r: &mut impl FontAsk<'v>, fonts: &mut Fonts) -> R<()> {
    let v = r.v();
    let names: Vec<String> = r
        .cell(crate::fields::cell::PDF_IMAGEFILES)?
        .map(|x| list_of(v, x))
        .unwrap_or_default()
        .iter()
        .map(|&n| str_of(v, n))
        .collect();
    if names.is_empty() {
        return Ok(());
    }
    fonts.ps = default_ps_map_with(r)?;
    for n in names {
        if let Some(b) = writer_bytes(r, &n)? {
            fonts.files.insert(n.into_bytes(), b);
        }
    }
    Ok(())
}

/// The files image `spec` asks for where it is written: dry writes on a
/// writer of its own with the map, the files asked for and not given
/// (each found given to the next: a file one font asks for may name
/// another), added to the images' (`pdf:imagefiles`, [`image_fonts`]).
pub(crate) fn note_image_files(
    r: &mut Run<'_, '_>,
    spec: &phitex_pdf::ImageSpec,
    set: impl Fn(&mut PdfState),
) -> R<()> {
    let v = r.v;
    let mut fonts = Fonts {
        ps: default_ps_map(r)?,
        ..Fonts::default()
    };
    let mut have: BTreeSet<Vec<u8>> = BTreeSet::new();
    for _ in 0..4 {
        let mut st = PdfState::new(PdfParams::default());
        set(&mut st);
        if let Ok(n) = st.ximage(spec.clone()) {
            let _ = st.write_ximage(n, &fonts);
        }
        let missed = std::mem::take(&mut *fonts.missed.locked());
        let new: Vec<Vec<u8>> = missed.into_iter().filter(|n| !have.contains(n)).collect();
        if new.is_empty() {
            break;
        }
        for n in new {
            if let Some(b) = file_bytes(r, &String::from_utf8_lossy(&n))? {
                fonts.files.insert(n.clone(), b);
            }
            have.insert(n);
        }
    }
    if crate::exec::obs_flag!("PHITEX_PDF_TRACE") {
        eprintln!(
            "  image files: {:?} (map {})",
            have.iter()
                .map(|n| String::from_utf8_lossy(n).into_owned())
                .collect::<Vec<_>>(),
            fonts.ps.is_some()
        );
    }
    if have.is_empty() {
        return Ok(());
    }
    let mut all: BTreeSet<String> = r
        .get_loc(crate::fields::cell::PDF_IMAGEFILES)?
        .map(|x| list_of(v, x))
        .unwrap_or_default()
        .iter()
        .map(|&n| str_of(v, n))
        .collect();
    let n0 = all.len();
    all.extend(have.iter().map(|n| String::from_utf8_lossy(n).into_owned()));
    if all.len() != n0 {
        let x = v.list(all.iter().map(|n| v.str(n)).collect());
        r.set_cell(crate::fields::cell::PDF_IMAGEFILES, x, true);
    }
    Ok(())
}

/// `ids` added to the fonts of the forms made so far (`\pdfxform`).
pub(crate) fn add_form_fonts(r: &mut Run<'_, '_>, ids: &[u32]) -> R<()> {
    let v = r.v;
    let mut all: BTreeSet<u32> = form_fonts(r)?.into_iter().collect();
    let n = all.len();
    all.extend(ids.iter().copied());
    if all.len() != n {
        let x = v.list(all.into_iter().map(|f| v.int(i64::from(f))).collect());
        r.set_cell(crate::fields::cell::PDF_FORMFONTS, x, true);
    }
    Ok(())
}

/// One font as the writer asks for it.
struct Font {
    name: Vec<u8>,
    /// The font as loaded ([`crate::fonts::load`], shared: its metrics
    /// not copied for every page that uses the font).
    loaded: Arc<crate::fonts::Loaded>,
    entry: Option<MapEntry>,
    ff: Option<Arc<[u8]>>,
    enc: Option<Arc<[u8]>>,
}

/// The fonts a step needs, the files map lines name, and the space
/// font's number if loaded.
#[derive(Default)]
pub(crate) struct Fonts {
    by_id: FxHashMap<FontId, Font>,
    pub(crate) files: FxHashMap<Vec<u8>, Arc<[u8]>>,
    space: Option<FontId>,
    pub(crate) ps: Option<Arc<PsMap>>,
    /// The files asked for and not given (a dry run's findings).
    pub(crate) missed: Mutex<BTreeSet<Vec<u8>>>,
    /// The virtual fonts `do_vf` reads, by font.
    vfs: FxHashMap<FontId, VirtualFont>,
    /// The virtual fonts' local fonts that are none of the step's own
    /// (by name and size, never by number: [`LOCAL_FONTS`] + the index
    /// is the step's handle of one, which the link resolves against the
    /// fonts loaded before it, [`FontNums`]).
    locals: Vec<(String, i32, Fresh)>,
    /// The expanded fonts' expansions (`pdf_font_blink`,
    /// `pdf_font_expand_ratio`, `pdf_font_auto_expand`).
    exp: FxHashMap<FontId, Expansion>,
    /// An expanded virtual font's base (`auto_expand_vf`).
    vf_base: FxHashMap<FontId, FontId>,
    /// An expandable virtual font's stretch and shrink limits: its local
    /// fonts are expanded where it is read in (`vf_def_font`).
    vf_exp: FxHashMap<FontId, (i32, i32)>,
    /// What the run that made them read ([`FontsRec`]): none for fonts
    /// made of no run's reads.
    pub(crate) rec: Option<Box<FontsRec>>,
}

/// The first handle of a virtual font's local font in a step's fonts
/// ([`Fonts::locals`]); the link's own for the local fonts it numbers
/// ([`FontNums::local`]) begin at [`LINK_LOCALS`]. Both above any font
/// the engine numbers and below [`SPACE_FONT`].
const LOCAL_FONTS: FontId = 0x6000_0000;

/// A local font made anew where its virtual font is read in, whatever
/// fonts there are (`auto_expand_vf`: an expanded virtual font's local
/// fonts, each its base's expanded): its path, the expanded virtual
/// font of the step's own fonts it is reached from and the local fonts'
/// indices from there. A local font so made is an expanded virtual font
/// in turn where its base is virtual (microtype's letter-spaced
/// `pplrc9d`, expanded): its local fonts' paths go on from its own, for
/// its handle is the step's ([`LOCAL_FONTS`]), another on each page, and
/// pdfTeX makes them once, where the font is first shipped.
///
/// Example: `pplrc9d+80ls+20`'s local font `pplrc9d+20` is `(f, [0])`,
/// and that one's local `pplrc8r+20` is `(f, [0, 0])` on every page.
type Fresh = Option<(FontId, Vec<usize>)>;
const LINK_LOCALS: FontId = 0x7000_0000;

impl Fonts {
    /// Local font `g`'s name and size, and whether it is made anew
    /// ([`Fresh`]), if `g` is a handle of one.
    fn local(&self, g: FontId) -> Option<(&str, i32, &Fresh)> {
        let i = usize::try_from(g.checked_sub(LOCAL_FONTS)?).ok()?;
        self.locals.get(i).map(|(n, s, f)| (n.as_str(), *s, f))
    }

    /// Font `g`'s name and size: a local font's, or one of the step's.
    fn name_size(&self, g: FontId) -> Option<(String, i32)> {
        if let Some((n, s, _)) = self.local(g) {
            return Some((n.to_owned(), s));
        }
        let x = self.by_id.get(&g)?;
        Some((
            String::from_utf8_lossy(&x.name).into_owned(),
            x.loaded.at.size,
        ))
    }

    /// A digest of the fonts as the writer sees them (a memo key):
    /// names, sizes, map entries, the files' bytes.
    pub(crate) fn digest(&self) -> u64 {
        let mut ids: Vec<&FontId> = self.by_id.keys().collect();
        ids.sort_unstable();
        let mut h = 0;
        for f in ids {
            let x = &self.by_id[f];
            let words = [
                u64::from(*f),
                u64::from_ne_bytes(i64::from(x.loaded.at.size).to_ne_bytes()),
            ];
            h = phitex_defuse::hash_words(h, &words);
            h = phitex_defuse::hash_bytes(h, &x.name);
            h = phitex_defuse::hash_bytes(h, format!("{:?}", x.entry).as_bytes());
            for b in [&x.ff, &x.enc] {
                h = phitex_defuse::hash_words(h, &[b.as_ref().map_or(0, blob_hash)]);
            }
        }
        let mut files: Vec<_> = self.files.iter().collect();
        files.sort_unstable_by(|a, b| a.0.cmp(b.0));
        for (n, b) in files {
            h = phitex_defuse::hash_words(phitex_defuse::hash_bytes(h, n), &[blob_hash(b)]);
        }
        phitex_defuse::hash_words(h, &[u64::from(self.space.unwrap_or(0))])
    }

    /// Whether `o` is these fonts as [`Fonts::digest`] sees them,
    /// compared whole: the digest is a hash, a key's equality is this.
    pub(crate) fn same_as(&self, o: &Fonts) -> bool {
        // (no file and an empty one alike, as `blob_hash` has them)
        fn blob(a: Option<&Arc<[u8]>>, b: Option<&Arc<[u8]>>) -> bool {
            match (a.filter(|x| !x.is_empty()), b.filter(|x| !x.is_empty())) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a[..] == b[..],
                _ => false,
            }
        }
        self.space.unwrap_or(0) == o.space.unwrap_or(0)
            && self.by_id.len() == o.by_id.len()
            && self.by_id.iter().all(|(f, x)| {
                o.by_id.get(f).is_some_and(|y| {
                    x.name == y.name
                        && x.loaded.at.size == y.loaded.at.size
                        && x.entry == y.entry
                        && blob(x.ff.as_ref(), y.ff.as_ref())
                        && blob(x.enc.as_ref(), y.enc.as_ref())
                })
            })
            && self.files.len() == o.files.len()
            && self
                .files
                .iter()
                .all(|(n, b)| blob(Some(b), o.files.get(n)))
    }
}

/// An image file's bytes hashed with `seed` (`\\pdfximage`'s record of
/// the image, `crate::pdfprim`), memoized by their allocation as
/// [`blob_hash`] is: each `\\pdfximage` of one file shares its `Arc`
/// ([`text_bytes`]), and hashing the whole file for each was a fifth of
/// an icon set's manual (tablericons: one PDF of 6,000 pages, each
/// included).
pub(crate) fn image_hash(seed: u64, b: &Arc<[u8]>) -> u64 {
    type Memo = Mutex<FxHashMap<(usize, u64), (std::sync::Weak<[u8]>, u64)>>;
    static M: OnceLock<Memo> = OnceLock::new();
    let key = (Arc::as_ptr(b).cast::<u8>() as usize, seed);
    let m = M.get_or_init(|| Mutex::new(FxHashMap::default()));
    if let Some((w, h)) = m.locked().get(&key)
        && w.upgrade().is_some_and(|a| Arc::ptr_eq(&a, b))
    {
        return *h;
    }
    let h = phitex_defuse::hash_bytes(seed, b);
    let mut m = m.locked();
    if m.len() > 4096 {
        m.retain(|_, (w, _)| w.strong_count() > 0);
    }
    m.insert(key, (Arc::downgrade(b), h));
    h
}

/// The content hash of a file's bytes, memoized by their allocation
/// (every page's fonts share the files' `Arc`s, [`file_bytes`]); a
/// `Weak` checks the allocation is still the one hashed. The empty
/// file hashes as no file.
fn blob_hash(b: &Arc<[u8]>) -> u64 {
    type Memo = Mutex<FxHashMap<usize, (std::sync::Weak<[u8]>, u64)>>;
    static M: OnceLock<Memo> = OnceLock::new();
    if b.is_empty() {
        return 0;
    }
    let key = Arc::as_ptr(b).cast::<u8>() as usize;
    let m = M.get_or_init(|| Mutex::new(FxHashMap::default()));
    if let Some((w, h)) = m.locked().get(&key)
        && w.upgrade().is_some_and(|a| Arc::ptr_eq(&a, b))
    {
        return *h;
    }
    let h = phitex_defuse::hash_bytes(0, b).max(1);
    let mut m = m.locked();
    if m.len() > 4096 {
        m.retain(|_, (w, _)| w.strong_count() > 0);
    }
    m.insert(key, (Arc::downgrade(b), h));
    h
}

/// `pdftex.map`'s `ps_tree`.
type PsMap = BTreeMap<(Vec<u8>, i32, i32), MapEntry>;

type PsCache = Once<Arc<PsMap>>;

fn ps_maps() -> &'static PsCache {
    static C: OnceLock<PsCache> = OnceLock::new();
    C.get_or_init(|| Mutex::new(FxHashMap::default()))
}

/// `pdftex.map` by PostScript name: a pure function's memo.
pub(crate) fn default_ps_map(r: &mut Run<'_, '_>) -> R<Option<Arc<PsMap>>> {
    default_ps_map_with(&mut Recording { r, ans: Vec::new() })
}

/// [`default_ps_map`] of a font step ([`FontAsk`]).
fn default_ps_map_with<'v>(r: &mut impl FontAsk<'v>) -> R<Option<Arc<PsMap>>> {
    let v = r.v();
    let Some(x) = r.font_file("pdftex.map")? else {
        return Ok(None);
    };
    let Some(&m) = list_of(v, x).get(1) else {
        return Ok(None);
    };
    Ok(Some(once(ps_maps(), m.raw(), || {
        Arc::new(parse_map_ps(&bytes_of(&str_of(v, m))))
    })))
}

impl FontSource for Fonts {
    fn metrics(&self, f: FontId) -> &ScaledFont {
        static EMPTY: OnceLock<ScaledFont> = OnceLock::new();
        self.by_id.get(&f).map_or_else(
            || {
                EMPTY.get_or_init(|| ScaledFont {
                    size: 0,
                    design_size: 0,
                    chars: Vec::new(),
                    kerns: Vec::new(),
                    params: Vec::new(),
                })
            },
            |x| &x.loaded.at,
        )
    }
    fn name(&self, f: FontId) -> &[u8] {
        self.by_id.get(&f).map_or(&[], |x| &x.name)
    }
    fn map_entry(&self, f: FontId) -> Option<MapEntry> {
        self.by_id.get(&f)?.entry.clone()
    }
    fn font_file(&self, f: FontId) -> Option<Vec<u8>> {
        self.by_id.get(&f)?.ff.as_ref().map(|b| b.to_vec())
    }
    fn encoding_file(&self, f: FontId) -> Option<Vec<u8>> {
        self.by_id.get(&f)?.enc.as_ref().map(|b| b.to_vec())
    }
    fn file(&self, name: &[u8]) -> Option<Vec<u8>> {
        self.file_shared(name).map(|b| b.to_vec())
    }
    fn font_file_shared(&self, f: FontId) -> Option<Arc<[u8]>> {
        self.by_id.get(&f)?.ff.clone()
    }
    fn encoding_file_shared(&self, f: FontId) -> Option<Arc<[u8]>> {
        self.by_id.get(&f)?.enc.clone()
    }
    fn file_shared(&self, name: &[u8]) -> Option<Arc<[u8]>> {
        let f = self.files.get(name).cloned();
        if f.is_none() {
            self.missed.locked().insert(name.to_vec());
        }
        f
    }
    fn metrics_hash(&self, f: FontId) -> u128 {
        self.by_id.get(&f).map_or_else(
            || phitex_pdf::metrics_hash(self.metrics(f)),
            |x| {
                *x.loaded
                    .at_hash
                    .get_or_init(|| phitex_pdf::metrics_hash(&x.loaded.at))
            },
        )
    }
    fn map_by_ps_name(&self, ps_name: &[u8], slant: i32, extend: i32) -> Option<MapEntry> {
        self.ps
            .as_ref()?
            .get(&(ps_name.to_vec(), slant, extend))
            .cloned()
    }
    fn space_font(&self) -> Option<FontId> {
        self.space
    }
    fn virtual_font(&self, f: FontId) -> Option<VirtualFont> {
        self.vfs.get(&f).cloned()
    }
    fn expansion(&self, f: FontId) -> Option<Expansion> {
        self.exp.get(&f).copied()
    }
    /// None: a step names a font by its key, whatever fonts were
    /// loaded before it; the link names it as pdfTeX numbers it, by the
    /// line's loads in TeX's order ([`FontNums`]), and rewrites the
    /// page's content where the two differ ([`PdfState::replay_page`],
    /// its compression memoised by content): no step reads the order of
    /// the loads, so a font loaded earlier (an expanded instance a
    /// keystroke makes) runs no step after it again.
    fn tag(&self, _f: FontId) -> Option<FontId> {
        None
    }
}

/// `store_scaled` of `vf_def_font` (pdfTeX's vfpacket code, as §575
/// reads a TFM's sizes): a `fix_word` `sq` times the size `z`.
fn store_scaled_f(sq: i32, z: i32) -> i32 {
    let mut z = z;
    let mut alpha = 16;
    while z >= 0o40000000 {
        z /= 2;
        alpha += alpha;
    }
    let beta = 256 / alpha;
    let alpha = alpha * z;
    let u = if sq >= 0 {
        sq.cast_unsigned()
    } else {
        (sq + 0x4000_0000 + 0x4000_0000).cast_unsigned()
    };
    let [a, b, c, d] = u.to_be_bytes();
    let a = if sq >= 0 { a } else { a.wrapping_add(128) };
    let (b, c, d) = (i32::from(b), i32::from(c), i32::from(d));
    let sw = (((((d * z) / 0o400) + (c * z)) / 0o400) + (b * z)) / beta;
    if a == 0 { sw } else { sw - alpha }
}

/// A file's bytes, `None` if absent.
pub(crate) fn file_bytes(r: &mut Run<'_, '_>, name: &str) -> R<Option<Arc<[u8]>>> {
    let v = r.v;
    Ok(writer_lookup(r, name)?.and_then(|x| list_of(v, x).get(1).map(|&t| text_bytes(v, t))))
}

/// The file the writer reads, found ([`file_bytes`]).
fn writer_lookup(r: &mut Run<'_, '_>, name: &str) -> R<Option<ValueId>> {
    // (the writer's lookup: a file absent here is no read-back point)
    let was = std::mem::replace(&mut r.writer_lookup, true);
    let found = r.font_file(name);
    r.writer_lookup = was;
    found
}

/// [`file_bytes`] of a font step ([`FontAsk`]).
fn writer_bytes<'v>(r: &mut impl FontAsk<'v>, name: &str) -> R<Option<Arc<[u8]>>> {
    let v = r.v();
    Ok(r.writer_file(name)?
        .and_then(|x| list_of(v, x).get(1).map(|&t| text_bytes(v, t))))
}

/// A file's text `t` as its bytes, one shared copy per text: a pure
/// function's memo by the text's value. Every page step asks for its
/// fonts' files, and every `\pdfximage` of a page of one PDF for that
/// file (hwemoji's 3600 pages of one 7 MB file: a copy each, kept by
/// each image's record to the link, held 27 GB).
pub(crate) fn text_bytes(v: &Values, t: ValueId) -> Arc<[u8]> {
    static M: OnceLock<Once<Arc<[u8]>>> = OnceLock::new();
    let m = M.get_or_init(|| Mutex::new(FxHashMap::default()));
    once(m, t.raw(), || Arc::from(bytes_of(&str_of(v, t))))
}

/// `pdftex.map`, parsed.
fn default_map_with<'v>(r: &mut impl FontAsk<'v>) -> R<Option<Arc<Map>>> {
    let v = r.v();
    let Some(x) = r.font_file("pdftex.map")? else {
        return Ok(None);
    };
    let Some(&m) = list_of(v, x).get(1) else {
        return Ok(None);
    };
    Ok(Some(once(maps(), m.raw(), || {
        Arc::new(phitex_pdf::map::MapIndex::new(Arc::from(bytes_of(
            &str_of(v, m),
        ))))
    })))
}

/// The fonts `ids` as the writer asks for them, with the files of the
/// map lines read so far; `space`: with `pdftexspace` too.
pub(crate) fn fonts_for(r: &mut Run<'_, '_>, ids: &[u32], space: bool) -> R<Fonts> {
    fonts_recorded(r, ids, space, true)
}

/// One answer a font step was given ([`FontAsk`]), in the order it
/// asked: a value (a font's info, a file found, a cell), an expanded
/// font's parameters, a PK request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Ans {
    X(Option<ValueId>),
    Exp(Option<(i32, i32, i32, bool)>),
    Pk(String, String),
}

/// What made a step's fonts ([`Fonts::rec`]): the question
/// ([`fonts_for_with`]'s arguments, then whether [`image_fonts`] was
/// asked too) and every answer the run gave, in order. The fonts are a
/// function of it: a graph loaded makes them again by answering the same
/// questions from it ([`fonts_again`]): the persisted graph's record of
/// a page's or a command's fonts (docs/spec-persisted-graph.md §2.2.4).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct FontsRec {
    pub ids: Vec<u32>,
    pub space: bool,
    pub read_in: bool,
    pub image: bool,
    pub ans: Vec<Ans>,
}

impl FontsRec {
    /// The values its answers hold.
    pub(crate) fn values(&self, keep: &mut dyn FnMut(ValueId)) {
        for a in &self.ans {
            if let Ans::X(Some(x)) = a {
                keep(*x);
            }
        }
    }
}

/// What a font step reads ([`fonts_for_with`], [`image_fonts_with`]):
/// the run's state (`Recording`, each answer kept), or the answers a
/// run gave, again (`Replay`).
pub(crate) trait FontAsk<'v> {
    fn v(&self) -> &'v Values;
    /// Font `f`'s info field.
    fn info(&mut self, f: u32) -> R<Option<ValueId>>;
    /// A font file found (`Run::font_file`).
    fn font_file(&mut self, name: &str) -> R<Option<ValueId>>;
    /// A file the writer reads ([`file_bytes`]'s lookup).
    fn writer_file(&mut self, name: &str) -> R<Option<ValueId>>;
    /// `crate::pdfprim::expand_params`.
    fn expand(&mut self, f: i64) -> R<Option<(i32, i32, i32, bool)>>;
    /// [`pk_request`].
    fn pk(&mut self, name: &str, size: i32, dsize: i32) -> R<(String, String)>;
    /// A static cell (`Run::get_loc`).
    fn cell(&mut self, c: u32) -> R<Option<ValueId>>;
}

/// The run's answers, each kept in `ans`.
struct Recording<'q, 'c, 'a> {
    r: &'q mut Run<'c, 'a>,
    ans: Vec<Ans>,
}

impl<'a> FontAsk<'a> for Recording<'_, '_, 'a> {
    fn v(&self) -> &'a Values {
        self.r.v
    }
    fn info(&mut self, f: u32) -> R<Option<ValueId>> {
        let x = self.r.font_get(f, crate::fields::FontCell::Info)?;
        self.ans.push(Ans::X(x));
        Ok(x)
    }
    fn font_file(&mut self, name: &str) -> R<Option<ValueId>> {
        let x = self.r.font_file(name)?;
        self.ans.push(Ans::X(x));
        Ok(x)
    }
    fn writer_file(&mut self, name: &str) -> R<Option<ValueId>> {
        let x = writer_lookup(self.r, name)?;
        self.ans.push(Ans::X(x));
        Ok(x)
    }
    fn expand(&mut self, f: i64) -> R<Option<(i32, i32, i32, bool)>> {
        let x = crate::pdfprim::expand_params(self.r, f)?;
        self.ans.push(Ans::Exp(x));
        Ok(x)
    }
    fn pk(&mut self, name: &str, size: i32, dsize: i32) -> R<(String, String)> {
        let (a, b) = pk_request(self.r, name, size, dsize)?;
        self.ans.push(Ans::Pk(a.clone(), b.clone()));
        Ok((a, b))
    }
    fn cell(&mut self, c: u32) -> R<Option<ValueId>> {
        let x = self.r.get_loc(c)?;
        self.ans.push(Ans::X(x));
        Ok(x)
    }
}

/// A run's answers given again, in their order ([`fonts_again`]); `bad`
/// where a question is not of the kind answered, or none is left.
struct Replay<'v, 'q> {
    v: &'v Values,
    ans: &'q [Ans],
    i: usize,
    bad: bool,
}

impl Replay<'_, '_> {
    fn next(&mut self) -> Option<&Ans> {
        let a = self.ans.get(self.i);
        self.i += 1;
        if a.is_none() {
            self.bad = true;
        }
        a
    }
    fn x(&mut self) -> Option<ValueId> {
        if let Some(Ans::X(x)) = self.next() {
            return *x;
        }
        self.bad = true;
        None
    }
}

impl<'v> FontAsk<'v> for Replay<'v, '_> {
    fn v(&self) -> &'v Values {
        self.v
    }
    fn info(&mut self, _: u32) -> R<Option<ValueId>> {
        Ok(self.x())
    }
    fn font_file(&mut self, _: &str) -> R<Option<ValueId>> {
        Ok(self.x())
    }
    fn writer_file(&mut self, _: &str) -> R<Option<ValueId>> {
        Ok(self.x())
    }
    fn expand(&mut self, _: i64) -> R<Option<(i32, i32, i32, bool)>> {
        if let Some(Ans::Exp(x)) = self.next() {
            return Ok(*x);
        }
        self.bad = true;
        Ok(None)
    }
    fn pk(&mut self, _: &str, _: i32, _: i32) -> R<(String, String)> {
        if let Some(Ans::Pk(a, b)) = self.next() {
            return Ok((a.clone(), b.clone()));
        }
        self.bad = true;
        Ok((String::new(), String::new()))
    }
    fn cell(&mut self, _: u32) -> R<Option<ValueId>> {
        Ok(self.x())
    }
}

/// [`fonts_for_with`] of the run, its answers kept with the fonts
/// ([`Fonts::rec`]).
fn fonts_recorded(r: &mut Run<'_, '_>, ids: &[u32], space: bool, read_in: bool) -> R<Fonts> {
    let mut a = Recording { r, ans: Vec::new() };
    let mut out = fonts_for_with(&mut a, ids, space, read_in)?;
    out.rec = Some(Box::new(FontsRec {
        ids: ids.to_vec(),
        space,
        read_in,
        image: false,
        ans: a.ans,
    }));
    Ok(out)
}

/// The fonts of record `rec` made again of `v`'s values: the questions
/// its run asked, answered as they were. `None` where it asks another
/// question than its run did, or fewer (the record is not of these
/// fonts).
pub(crate) fn fonts_again(v: &Values, rec: FontsRec) -> Option<Fonts> {
    let mut a = Replay {
        v,
        ans: &rec.ans,
        i: 0,
        bad: false,
    };
    let mut out = fonts_for_with(&mut a, &rec.ids, rec.space, rec.read_in).ok()?;
    if rec.image {
        image_fonts_with(&mut a, &mut out).ok()?;
    }
    if a.bad || a.i != rec.ans.len() {
        return None;
    }
    out.rec = Some(Box::new(rec));
    Some(out)
}

/// [`fonts_for`]; `read_in`: the virtual fonts read in (`do_vf`: their
/// packets, their local fonts), else each font as its metrics alone (a
/// step that reads no font in, `\\pdffontattr`'s: the link numbers no
/// local font for it, [`FontNums::resolve`]).
#[allow(clippy::too_many_lines)]
fn fonts_for_with<'v>(
    r: &mut impl FontAsk<'v>,
    ids: &[u32],
    space: bool,
    read_in: bool,
) -> R<Fonts> {
    let v = r.v();
    let mut out = Fonts::default();
    // (no font asked, a PDF command's (a link, a destination): nothing of
    // the map, the loads' numbers or the fonts read, only the map lines'
    // files)
    if ids.is_empty() && !space {
        map_line_files(r, &mut out)?;
        return Ok(out);
    }
    let map = default_map_with(r)?;
    // the fonts' fields, defined once at their loads (`[id, name, size,
    // file, size asked]`), then the virtual fonts' local fonts
    // (`vf_def_font`): a local font of a name and size this step has is
    // that font, else a handle of its own ([`Fonts::locals`]); nothing of
    // the document's font table is read, the link numbers the local fonts
    let mut known: Vec<(u32, crate::fonts::Info)> = Vec::new();
    for &f in ids {
        if let Some(i) = crate::fonts::info(v, r.info(f)?)
            && i.file.is_some()
            && !known.iter().any(|x| x.0 == f)
        {
            known.push((f, i));
        }
    }
    // (every step asks for its fonts' virtual files itself: no memo of
    // another step's answer, so a file appearing runs every step that
    // asked)
    let mut k = 0;
    while k < known.len() {
        let (f, name, size, ls) = (
            known[k].0,
            known[k].1.name.clone(),
            known[k].1.size,
            known[k].1.ls,
        );
        let ex = known[k].1.ex;
        k += 1;
        if let Some((b, e, auto)) = ex {
            // an expanded font: its base with it (its virtual font, if
            // the base has one, made below)
            let Ok(g) = u32::try_from(b) else {
                continue;
            };
            if !known.iter().any(|x| x.0 == g) {
                let Some(i) = crate::fonts::info(v, r.info(g)?).filter(|i| i.file.is_some()) else {
                    continue;
                };
                known.push((g, i));
            }
            out.exp.insert(
                f,
                Expansion {
                    base: g,
                    ratio: e,
                    auto,
                },
            );
            continue;
        }
        if !read_in {
            continue;
        }
        if let Some(ls) = ls {
            // a letter-spaced font: its packets made here, its one local
            // font the font it spaces (`letter_space_font`)
            let Ok(g) = u32::try_from(ls.base) else {
                continue;
            };
            if !known.iter().any(|x| x.0 == g) {
                let Some(i) = crate::fonts::info(v, r.info(g)?).filter(|i| i.file.is_some()) else {
                    continue;
                };
                known.push((g, i));
            }
            let Some(l) = crate::fonts::load_info(v, &known[k - 1].1) else {
                continue;
            };
            let packets = Arc::new(ls.packets(&l.tfm));
            out.vfs.insert(
                f,
                VirtualFont {
                    fonts: vec![(0, g)],
                    packets,
                },
            );
            continue;
        }
        let Some(b) = writer_bytes(r, &format!("{name}.vf"))? else {
            continue;
        };
        let Ok(vf) = phitex_tfm::parse_vf(&b) else {
            continue;
        };
        if let Some((st, sh, _, _)) = r.expand(i64::from(f))? {
            out.vf_exp.insert(f, (st, sh));
        }
        let mut fonts = Vec::new();
        for lf in &vf.fonts {
            let fs = store_scaled_f(lf.scaled, size);
            let lname = String::from_utf8_lossy(&lf.name).into_owned();
            let g = if let Some(x) = known.iter().find(|x| x.1.name == lname && x.1.size == fs) {
                x.0
            } else if let Some(file) = r.font_file(&format!("{lname}.tfm"))? {
                let g = LOCAL_FONTS + u32::try_from(out.locals.len()).unwrap_or(0);
                out.locals.push((lname.clone(), fs, None));
                known.push((
                    g,
                    crate::fonts::Info {
                        name: lname,
                        size: fs,
                        dsize: 0,
                        file: Some(file),
                        s: fs,
                        ls: None,
                        ex: None,
                        nolig: false,
                        untagged: Vec::new(),
                    },
                ));
                g
            } else {
                // (`read_font_info` failing: the null font)
                0
            };
            fonts.push((lf.number, g));
        }
        let packets = Arc::new(
            vf.chars
                .iter()
                .filter_map(|c| Some((u8::try_from(c.code).ok()?, c.dvi.to_vec())))
                .collect(),
        );
        out.vfs.insert(f, VirtualFont { fonts, packets });
    }
    // the expanded virtual fonts: the base's packets, each local font the
    // base's expanded anew (`auto_expand_vf`); a local font so expanded
    // whose base is virtual too is an expanded virtual font in turn
    // (`do_vf` of it calls `auto_expand_vf` again: microtype's
    // letter-spaced small caps, a virtual font over mathpazo's virtual
    // `pplrc9d`, expanded), so the fonts pushed here are walked as well
    let mut k = 0;
    while k < known.len() {
        let (f, ex) = (known[k].0, known[k].1.ex);
        k += 1;
        let Some((b, e, true)) = ex else { continue };
        let Some(bvf) = u32::try_from(b).ok().and_then(|b| out.vfs.get(&b)).cloned() else {
            continue;
        };
        let mut fonts = Vec::new();
        for (idx, &(num, g)) in bvf.fonts.iter().enumerate() {
            let Some(gi) = known.iter().find(|x| x.0 == g).map(|x| x.1.clone()) else {
                fonts.push((num, 0));
                continue;
            };
            let h = LOCAL_FONTS + u32::try_from(out.locals.len()).unwrap_or(0);
            let name = crate::fonts::expanded_name(&gi.name, e);
            let path = match out.local(f) {
                Some((_, _, Some((root, path)))) => {
                    let mut path = path.clone();
                    path.push(idx);
                    (*root, path)
                }
                _ => (f, vec![idx]),
            };
            out.locals.push((name.clone(), gi.size, Some(path)));
            out.exp.insert(
                h,
                Expansion {
                    base: g,
                    ratio: e,
                    auto: true,
                },
            );
            known.push((
                h,
                crate::fonts::Info {
                    name,
                    ex: Some((i64::from(g), e, true)),
                    ..gi
                },
            ));
            fonts.push((num, h));
        }
        out.vfs.insert(
            f,
            VirtualFont {
                fonts,
                packets: bvf.packets.clone(),
            },
        );
        out.vf_base.insert(f, u32::try_from(b).unwrap_or(0));
    }
    let mut wanted = known;
    if space && let Some(x) = r.font_file("pdftexspace.tfm")? {
        // pdfTeX loads the space font at the shipout that first needs
        // it, as the next internal font number (the engine numbers no
        // font for it)
        let id = // a page written apart: one id for every page, outside the
            // fonts' range, numbered by the link where it is first
            // loaded ([`FontNums`])
            SPACE_FONT;
        wanted.push((
            id,
            crate::fonts::Info {
                name: "pdftexspace".to_owned(),
                size: 0,
                dsize: 0,
                file: Some(x),
                s: -1000,
                ls: None,
                ex: None,
                nolig: false,
                untagged: Vec::new(),
            },
        ));
        out.space = Some(id);
    }
    for (id, i) in wanted {
        let name = i.name.clone();
        let Some(l) = crate::fonts::load_info(v, &i) else {
            continue;
        };
        let entry = if Some(id) == out.space {
            // `mapfile.c`: the line pdfTeX adds for its space font
            parse_line(b"pdftexspace PdfTeX-Space <pdftexspace.pfb")
        } else if i.ls.is_some() {
            // (a letter-spaced font is virtual: no map line)
            None
        } else {
            map.as_ref().and_then(|m| m.get(name.as_bytes()))
        };
        let mut get = |n: Option<&[u8]>| -> R<Option<Arc<[u8]>>> {
            match n {
                Some(n) => writer_bytes(r, &String::from_utf8_lossy(n)),
                None => Ok(None),
            }
        };
        let ff = get(entry.as_ref().and_then(|e| e.ff_name.as_deref()))?;
        let enc = get(entry.as_ref().and_then(|e| e.encname.as_deref()))?;
        // a real font that is not scalable (no map line, or a PK one):
        // its PK file at the resolution `writepk` asks for ([`pk_request`])
        if entry.as_ref().is_none_or(MapEntry::is_pk)
            && Some(id) != out.space
            && i.ls.is_none()
            && i.ex.is_none()
            && !out.vfs.contains_key(&id)
        {
            let (key, request) = r.pk(&name, l.at.size, l.at.design_size)?;
            if let Some(b) = writer_bytes(r, &request)? {
                out.files.insert(key.into_bytes(), b);
            }
        }
        out.by_id.insert(
            id,
            Font {
                name: name.into_bytes(),
                loaded: l.clone(),
                entry,
                ff,
                enc,
            },
        );
    }
    map_line_files(r, &mut out)?;
    Ok(out)
}

/// The PK file a font that is not scalable asks for (`writepk`'s
/// `kpse_find_pk`): `<name>.<dpi>pk` (`cmr10.600pk`), the resolution
/// `kpse_magstep_fix` of `\pdfpkresolution` scaled by the font's size
/// over its design size ([`phitex_pdf::pk_dpi`]); and the name the finder
/// is asked for, with the glyph settings pdfTeX gives `kpse_init_prog`
/// (`\pdfpkresolution`, `\pdfpkmode`, [`phitex_pdf::pk_request`]). The
/// finder looks it up as kpathsea's PK search does (`$PKFONTS`), and
/// makes a missing one (mktexpk) where it can.
pub(crate) fn pk_request(
    r: &mut Run<'_, '_>,
    name: &str,
    size: i32,
    design_size: i32,
) -> R<(String, String)> {
    let res = phitex_pdf::fixed_pk_resolution(r.param("pdfpkresolution")?);
    let dpi = phitex_pdf::pk_dpi(size, design_size, res);
    let v = r.v;
    let f = r.ops.fields.param(v, "pdfpkmode");
    let toks = crate::val::toks_of(v, r.get_f(f)?);
    let mut mode = String::new();
    r.show_toks_into(&mut mode, &toks)?;
    let key = String::from_utf8_lossy(&phitex_pdf::pk_file_name(name.as_bytes(), dpi)).into_owned();
    let request = phitex_pdf::pk_request(
        name.as_bytes(),
        dpi,
        u32::try_from(res).unwrap_or(0),
        Some(mode.as_str()),
    );
    Ok((key, request))
}

/// The files of the `\pdfmapline`s and `\pdfmapfile`s read so far, into
/// `out` ([`fonts_for`]).
fn map_line_files<'v>(r: &mut impl FontAsk<'v>, out: &mut Fonts) -> R<()> {
    let v = r.v();
    let maps_cell = r
        .cell(crate::fields::cell::PDF_MAPS)?
        .map(|x| list_of(v, x))
        .unwrap_or_default();
    // (`PHITEX_FONTS_TRACE=1`, observe: what a page's font step reads)
    if crate::exec::obs_flag!("PHITEX_FONTS_TRACE") {
        eprintln!(
            "fonts-for: fonts {} vfs {} map entries {:?}",
            out.by_id.len(),
            out.vfs.len(),
            maps_cell
                .iter()
                .map(|&e| list_of(v, e)
                    .iter()
                    .map(|&y| v.render(y).chars().take(40).collect::<String>())
                    .collect::<Vec<_>>())
                .collect::<Vec<_>>()
        );
    }
    for e in maps_cell {
        let ys = list_of(v, e);
        let file = ys.first().map(|&k| str_of(v, k)).as_deref() == Some("file");
        let text = ys.get(1).map(|&t| str_of(v, t)).unwrap_or_default();
        let t = text.trim_start_matches(['+', '=', '-', ' ']);
        let mut lines: Vec<MapEntry> = Vec::new();
        if file {
            let name = t.split(' ').next().unwrap_or_default().to_owned();
            if let Some(b) = writer_bytes(r, &name)? {
                out.files.insert(name.into_bytes(), b.clone());
                lines.extend(parse_map(&b).into_values());
            }
        } else {
            lines.extend(parse_line(&bytes_of(t)));
        }
        for m in lines {
            for n in [m.ff_name.clone(), m.encname.clone()].into_iter().flatten() {
                if !out.files.contains_key(&n)
                    && let Some(b) = writer_bytes(r, &String::from_utf8_lossy(&n))?
                {
                    out.files.insert(n, b);
                }
            }
        }
    }
    Ok(())
}

/// A fresh writer state: nothing written yet.
fn fresh(v: &Values, date: String, jobname: &str, g2u: Option<ValueId>) -> PdfState {
    let p = PdfParams {
        date,
        banner: BANNER.to_owned(),
        // (the `/ID` is a hash of its bytes)
        output_file_name: format!("{}.pdf", crate::names::to_host(false, jobname)),
        ..PdfParams::default()
    };
    // the `\pdfglyphtounicode` table a format carries (`dumptounicode`,
    // pdfTeX §1502; `undumptounicode`, §1503): a fresh writer state, a
    // format loaded, starts from it. Made once per table (its value in
    // its values table) and shared by every writer started from it: the
    // writer's tables are shared until changed, so a page written apart
    // or a link starts from it without copying or hashing it again.
    let mut st = match g2u {
        None => PdfState::new(PdfParams::default()),
        Some(t) => g2u_cell((v.instance(), t.raw()))
            .get_or_init(|| g2u_state(&g2u_pairs(v, t)))
            .clone(),
    };
    *st.params_mut() = p;
    st
}

/// The fresh writers of [`fresh`] by their glyph table (values instance,
/// value), the latest few, each made once: a writer that asks while it is
/// being made waits for it, the table's lock held only to find its cell.
type G2uStates = Mutex<Vec<((u64, u64), Arc<OnceLock<PdfState>>)>>;

/// [`G2uStates`], the process's.
fn g2u_states() -> &'static G2uStates {
    static M: OnceLock<G2uStates> = OnceLock::new();
    M.get_or_init(|| Mutex::new(Vec::new()))
}

/// The cell of the fresh writer for glyph table `key` ([`G2uStates`]).
fn g2u_cell(key: (u64, u64)) -> Arc<OnceLock<PdfState>> {
    let mut m = g2u_states().locked();
    if let Some(k) = m.iter().position(|e| e.0 == key) {
        return m[k].1.clone();
    }
    if m.len() >= 4 {
        m.remove(0);
    }
    let c = Arc::new(OnceLock::new());
    m.push((key, c.clone()));
    c
}

/// The glyph table `t`'s entries as bytes.
fn g2u_pairs(v: &Values, t: ValueId) -> Vec<(Vec<u8>, Vec<u8>)> {
    list_of(v, t)
        .into_iter()
        .filter_map(|e| match list_of(v, e)[..] {
            [a, b] => Some((bytes_of(&str_of(v, a)), bytes_of(&str_of(v, b)))),
            _ => None,
        })
        .collect()
}

/// A fresh writer with the glyph table `pairs`, its sums taken (a clone's
/// are then up to date).
fn g2u_state(pairs: &[(Vec<u8>, Vec<u8>)]) -> PdfState {
    let mut st = PdfState::new(PdfParams::default());
    for (a, b) in pairs {
        st.glyph_to_unicode(a, b);
    }
    let _ = st.digest();
    st
}

/// The fresh writer for the format's glyph table `t`, made now on a thread
/// of its own: the job's first writers find it made, not one of them
/// making it on the critical path while the others wait for it.
pub(crate) fn warm_g2u(v: &Values, t: ValueId) {
    let cell = g2u_cell((v.instance(), t.raw()));
    if cell.get().is_some() {
        return;
    }
    let pairs = g2u_pairs(v, t);
    crate::exec::thread(move || {
        cell.get_or_init(|| g2u_state(&pairs));
    });
}

/// A read-time command on the writer in PDF mode, with the fonts it
/// names: recorded in the line ([`XPAGES`]) where it runs, its step
/// kept for the link ([`Cmd`]). Nothing is read back: what TeX reads of
/// it is the caller's own count, as pdfTeX's counters give it
/// ([`page_offset`]); always `None`.
pub(crate) fn command(
    r: &mut Run<'_, '_>,
    input: ValueId,
    fonts: &[u32],
    step: Step,
) -> R<Option<CmdOut>> {
    command_with(r, input, fonts, true, step)
}

/// [`command`] for a step that reads no font in (`\\pdffontattr`,
/// `\\pdfnobuiltintounicode`: pdfTeX sets the font's field, no
/// `do_vf`): its fonts without their virtual files, so the link numbers
/// no virtual font's local fonts where it runs (pdfTeX numbers them where
/// a page or a command that calls `pdf_check_vf_cur_val` reads the font
/// in).
pub(crate) fn command_unread(
    r: &mut Run<'_, '_>,
    input: ValueId,
    fonts: &[u32],
    step: Step,
) -> R<Option<CmdOut>> {
    command_with(r, input, fonts, false, step)
}

/// [`command`]; `read_in`: its fonts' virtual files read
/// ([`fonts_for_with`]).
fn command_with(
    r: &mut Run<'_, '_>,
    input: ValueId,
    fonts: &[u32],
    read_in: bool,
    step: Step,
) -> R<Option<CmdOut>> {
    if r.param("pdfoutput")? <= 0 {
        return Ok(None);
    }
    let v = r.v;
    let mut fs = fonts_recorded(r, fonts, false, read_in)?;
    // (an image the command writes: the files its fonts ask for)
    image_fonts(r, &mut fs)?;
    let wparams = writer_params(r)?;
    // (the command's key: its node and its place among the node's
    // commands, the same in every round the node runs as this run)
    r.muts += 1;
    r.pdf_occ += 1;
    let key = phitex_defuse::hash_words(
        0x6364_6d6b_6579_0001,
        &[r.cx.node().raw(), r.pdf_occ as u64],
    )
    .max(1);
    // (the record's handle on the command: what the command is (its key,
    // its input, the fonts and parameters it runs with), never a count
    // of the commands made so far, which the threads' schedule orders;
    // two runs that make the same handle made the same command)
    let mut words = vec![r.cx.node().raw(), r.pdf_occ as u64, v.stable_raw(input)];
    words.extend(wparams.iter().map(|&p| u64::from(p.cast_unsigned())));
    let serial = phitex_defuse::hash_words(0x6364_6d73_6572_0001, &words);
    let serial = phitex_defuse::hash_words(serial, &[fs.digest()]);
    let serial = remember_cmd(
        &r.ops.pdf_cmds,
        serial,
        Cmd {
            step,
            fonts: fs,
            wparams,
            words: words.into(),
            node: r.cx.node().raw(),
            input: r.rec_load.then_some(input),
        },
    );
    r.pdf_cmd = serial;
    let key = i64::from_ne_bytes(key.to_ne_bytes());
    // (while the evaluation streams its pages: the command kept for the
    // pages drawn alone that name what it makes, [`StreamObjs`])
    if r.ops.stream.load(std::sync::atomic::Ordering::Relaxed) {
        let cmd = r.ops.pdf_cmds.locked().get(&serial).cloned();
        if let Some(cmd) = cmd {
            let c = Claim::of(v, input, serial, cmd);
            r.ops.stream_objs.locked().claim(key, c);
        }
    }
    let e = v.list(vec![
        v.str("cmd"),
        v.int(key),
        v.int(i64::from_ne_bytes(serial.to_ne_bytes())),
    ]);
    line_push(r, e);
    Ok(None)
}

/// At a collection ([`crate::collect`]): this build's pages no live run
/// names (`live`, its [`PAGE_KEYS`]) dropped with their written records,
/// the values the rest hold given to `keep`. With nothing running, every
/// page the line holds is one the last run that shipped it names; the
/// rest are the
/// pages of runs thrown away (the book's course edition at -j8: some
/// 5 GB of pages, their fonts and their boxes at 3100 s).
pub(crate) fn collect_pieces(v: &Values, live: &FxHashSet<u64>, keep: &mut dyn FnMut(ValueId)) {
    let inst = v.instance();
    let mut m = pieces().locked();
    m.retain(|k, pc| pc.inst != inst || live.contains(&k.1));
    for pc in m.values().filter(|pc| pc.inst == inst) {
        pc.params.iter().chain(&pc.lazy).for_each(|&x| keep(x));
        keep(pc.page);
        pc.whats.at.iter().for_each(|&(_, x, _)| keep(x));
        if let Some(r) = &pc.fonts.rec {
            r.values(keep);
        }
        pc.base_in
            .g2u
            .into_iter()
            .chain(pc.base_in.stacks)
            .chain(pc.base_in.maps)
            .for_each(&mut *keep);
    }
    let mut rs = records().locked();
    forget_glyphs(rs.extract_if(|k, _| !m.contains_key(k)).map(|(_, e)| e.2));
}

/// At a collection: the values the build's read-time commands were made
/// of ([`Step::values`]) and their fonts read ([`FontsRec`]), given to
/// `keep`: a build saved after it saves them (`crate::api::Build::save`).
pub(crate) fn collect_cmds(cmds: &CmdMemo, keep: &mut dyn FnMut(ValueId)) {
    for c in cmds.locked().values() {
        c.step.values(keep);
        c.input.into_iter().for_each(&mut *keep);
        if let Some(r) = &c.fonts.rec {
            r.values(keep);
        }
    }
}

/// At a collection: the link's memos of the last link dropped (the line,
/// the pieces, the writer's snapshots): the next link reads anew.
pub(crate) fn clear_link_memos() {
    *link_memo().locked() = None;
    *LINE_CACHE.locked() = None;
}

/// The pages of this build no record on the line names dropped, with
/// their written records ([`pieces`], [`records`]): run between
/// evaluations, as [`prune_cmds`]. A finisher run again ships its page
/// anew, another key where anything on it moved; the pages of the runs
/// thrown away stayed for the process's life (the book's course edition
/// at -j8: 0.6 GB of pages and their fonts at 900 s, growing with the
/// finishers' runs). Another build's pages are its own to prune.
pub(crate) fn prune_pieces(v: &Values, line: &[ValueId]) {
    let keep: FxHashSet<u64> = recs(v, line)
        .into_iter()
        .filter_map(|r| match r {
            Rec::Page(k) => Some(u64::from_ne_bytes(k.to_ne_bytes())),
            _ => None,
        })
        .collect();
    let inst = v.instance();
    let mut m = pieces().locked();
    m.retain(|k, pc| pc.inst != inst || keep.contains(&k.1));
    let mut rs = records().locked();
    forget_glyphs(rs.extract_if(|k, _| !m.contains_key(k)).map(|(_, e)| e.2));
}

/// The commands no record on the line names dropped ([`CmdMemo`]):
/// run between evaluations, when no run is in work. (During one, a run
/// that made a command may commit after a link read the line: the link
/// it re-asks would find the command gone, and write no file.)
pub(crate) fn prune_cmds(v: &Values, line: &[ValueId], cmds: &CmdMemo) {
    let mut m = cmds.locked();
    if m.len() <= 64 {
        return;
    }
    let keep: FxHashSet<u64> = recs(v, line)
        .into_iter()
        .filter_map(|r| match r {
            Rec::Cmd(s) => Some(s),
            _ => None,
        })
        .collect();
    if m.len() > 2 * keep.len() + 64 {
        m.retain(|s, _| keep.contains(s));
    }
}

fn param(v: &Values, xs: &[ValueId], k: usize) -> i32 {
    xs.get(k)
        .map_or(0, |&y| i32::try_from(int_of(v, y)).unwrap_or(0))
}

/// The page's parameters as `\shipout` read them.
pub(crate) fn page_params(v: &Values, p: &mut PdfParams, xs: &[ValueId]) {
    p.h_origin = param(v, xs, 1);
    p.v_origin = param(v, xs, 2);
    p.page_width = param(v, xs, 3);
    p.page_height = param(v, xs, 4);
    p.h_offset = param(v, xs, 5);
    p.v_offset = param(v, xs, 6);
    p.compress_level = param(v, xs, 7).clamp(0, 9);
    p.decimal_digits = param(v, xs, 8);
    p.minor_version = param(v, xs, 9);
    p.major_version = param(v, xs, 10);
    p.mag = param(v, xs, 11);
    p.obj_compress_level = param(v, xs, 13);
    p.gen_tounicode = param(v, xs, 14);
    p.pk_resolution = param(v, xs, 18);
    p.omit_procset = param(v, xs, 19);
    let text = |k: usize| {
        xs.get(k)
            .map(|&t| bytes_of(&str_of(v, t)))
            .filter(|t| !t.is_empty())
    };
    p.page_attr = text(15);
    p.pages_attr = text(16);
    p.page_resources = text(17);
}

/// The writer's data for a whatsit `\shipout` resolved
/// ([`crate::pdfprim::writer_data`]).
pub(crate) fn whatsit(v: &Values, d: ValueId) -> Option<Whatsit> {
    let ys = list_of(v, d);
    let kind = ys.first().map(|&k| str_of(v, k)).unwrap_or_default();
    let text = |k: usize| {
        ys.get(k)
            .map(|&t| bytes_of(&str_of(v, t)))
            .unwrap_or_default()
    };
    let int = |k: usize| ys.get(k).map_or(0, |&n| int_of(v, n));
    Some(match kind.as_str() {
        "lit" => Whatsit::Literal(
            match int(1) {
                2 => LiteralMode::DirectAlways,
                1 => LiteralMode::DirectPage,
                _ => LiteralMode::SetOrigin,
            },
            text(2),
        ),
        "cs" => Whatsit::ColorStack(
            usize::try_from(int(1)).unwrap_or(usize::MAX),
            match str_of(v, ys.get(2).copied()?).as_str() {
                "set" => ColorStackCmd::Set(text(3)),
                "push" => ColorStackCmd::Push(text(3)),
                "pop" => ColorStackCmd::Pop,
                _ => ColorStackCmd::Current,
            },
        ),
        "mx" => Whatsit::SetMatrix(text(1)),
        "save" => Whatsit::Save,
        "iwon" => Whatsit::InterwordSpaceOn,
        "iwoff" => Whatsit::InterwordSpaceOff,
        "fake" => Whatsit::FakeSpace,
        "rloff" => Whatsit::RunningLinkOff,
        "rlon" => Whatsit::RunningLinkOn,
        "restore" => Whatsit::Restore,
        // pdfTeX §1366 ff.: the nodes as `\pdfrefobj` ... `\pdfendthread`
        // made them ([`crate::pdfprim::extension`])
        "pdf:refobj" => Whatsit::RefObj(usize::try_from(int(1)).unwrap_or(0)),
        "pdf:refxform" => Whatsit::RefXForm(usize::try_from(int(1)).unwrap_or(0)),
        "pdf:refximage" => Whatsit::RefXImage(usize::try_from(int(1)).unwrap_or(0)),
        "pdf:annot" => Whatsit::Annot {
            objnum: int(1).cast_unsigned(),
            width: dim(int(2)),
            height: dim(int(3)),
            depth: dim(int(4)),
            data: text(5),
        },
        "pdf:startlink" => Whatsit::StartLink {
            objnum: int(1).cast_unsigned(),
            width: dim(int(2)),
            height: dim(int(3)),
            depth: dim(int(4)),
            attr: some(text(5)),
            action: action(v, ys.get(6).copied()?)?,
        },
        "pdf:endlink" => Whatsit::EndLink,
        "pdf:dest" => {
            let k = list_of(v, ys.get(2).copied()?);
            let kn = k.first().map(|&x| str_of(v, x)).unwrap_or_default();
            let ki = |j: usize| dim(k.get(j).map_or(0, |&x| int_of(v, x)));
            Whatsit::Dest {
                id: ident(v, ys.get(1).copied()?),
                struct_num: ys.get(3).map(|&n| dim(int_of(v, n))),
                kind: match kn.as_str() {
                    "fit" => DestKind::Fit,
                    "fith" => DestKind::FitH,
                    "fitv" => DestKind::FitV,
                    "fitb" => DestKind::FitB,
                    "fitbh" => DestKind::FitBH,
                    "fitbv" => DestKind::FitBV,
                    "fitr" => DestKind::FitR(ki(1), ki(2), ki(3)),
                    _ => DestKind::Xyz((k.len() > 1).then(|| ki(1))),
                },
            }
        }
        "pdf:thread" | "pdf:startthread" => Whatsit::Thread {
            start: kind == "pdf:startthread",
            id: ident(v, ys.get(1).copied()?),
            width: dim(int(2)),
            height: dim(int(3)),
            depth: dim(int(4)),
            attr: some(text(5)),
        },
        "pdf:endthread" => Whatsit::EndThread,
        "pdf:savepos" => Whatsit::SavePos,
        _ => return None,
    })
}

fn dim(x: i64) -> i32 {
    i32::try_from(x).unwrap_or(0)
}

/// `attr{...}`: absent when empty.
fn some(t: Vec<u8>) -> Option<Vec<u8>> {
    (!t.is_empty()).then_some(t)
}

/// An identifier as [`crate::pdfprim`] scans it: `["num", n]` or
/// `["name", text]` (a structure destination's, `snum` and `sname`).
fn ident(v: &Values, x: ValueId) -> Ident {
    let ys = list_of(v, x);
    match ys.first().map(|&k| str_of(v, k)).as_deref() {
        Some("name" | "sname") => Ident::Name(
            ys.get(1)
                .map(|&t| bytes_of(&str_of(v, t)))
                .unwrap_or_default(),
        ),
        _ => Ident::Num(dim(ys.get(1).map_or(0, |&n| int_of(v, n)))),
    }
}

/// An action as `scan_action` read it (pdfTeX §1360): `["user", text]`
/// or `[kind, file, page, id, window]`.
fn action(v: &Values, x: ValueId) -> Option<Action> {
    let ys = list_of(v, x);
    let kind = ys.first().map(|&k| str_of(v, k)).unwrap_or_default();
    let text = |k: usize| {
        ys.get(k)
            .map(|&t| bytes_of(&str_of(v, t)))
            .unwrap_or_default()
    };
    if kind == "user" {
        return Some(Action::User(text(1)));
    }
    let file = some(text(1));
    let window = u8::try_from(ys.get(4).map_or(0, |&n| int_of(v, n))).unwrap_or(0);
    let struct_id = ys
        .get(5)
        .copied()
        .filter(|&x| x != ValueId::UNIT)
        .map(|x| ident(v, x));
    match kind.as_str() {
        "goto" => {
            let page = ys.get(2).copied().filter(|&p| p != ValueId::UNIT);
            if let Some(p) = page {
                let ps = list_of(v, p);
                return Some(Action::Page {
                    file,
                    page: dim(ps.first().map_or(0, |&n| int_of(v, n))),
                    spec: ps
                        .get(1)
                        .map(|&t| bytes_of(&str_of(v, t)))
                        .unwrap_or_default(),
                    new_window: window,
                    struct_id: struct_id.clone(),
                });
            }
            Some(Action::Goto {
                file,
                id: ident(v, ys.get(3).copied()?),
                new_window: window,
                struct_id,
            })
        }
        "thread" => Some(Action::Thread {
            file,
            id: ident(v, ys.get(3).copied()?),
        }),
        _ => None,
    }
}

/// What the writer's whatsit of node data `w` is made of, as `\shipout`
/// resolves it: a `\special`'s node, the writer's data of a pdfTeX
/// whatsit, or nothing the writer sees ([`step::form_data`]).
pub(crate) fn writer_whatsit_src(r: &mut Run<'_, '_>, w: ValueId) -> R<step::WhatSrc> {
    let v = r.v;
    let xs = list_of(v, w);
    if xs.first().map(|&k| str_of(v, k)).as_deref() == Some("special") {
        return Ok(step::WhatSrc::Special(w));
    }
    Ok(crate::pdfprim::writer_data(r, &xs)?.map_or(step::WhatSrc::None, step::WhatSrc::Data))
}

/// The writer's whatsit of `\special` node `w`.
fn special_whatsit(v: &Values, w: ValueId) -> Whatsit {
    let xs = list_of(v, w);
    Whatsit::Special(bytes_of(
        &xs.get(1).map(|&s| str_of(v, s)).unwrap_or_default(),
    ))
}

/// The action of `\pdfcatalog ... openaction` (pdfTeX §1564).
pub(crate) fn action_of(v: &Values, x: ValueId) -> Option<Action> {
    action(v, x)
}

/// `pdf_ship_out` as a step: `page` is the `pages` entry (box, counts,
/// fonts, parameters, whatsit data).
#[allow(clippy::too_many_lines)]
pub(crate) fn ship(
    r: &mut Run<'_, '_>,
    page: ValueId,
    bx: BoxNode,
    side: &Side,
    ids: &[u32],
) -> R<()> {
    let v = r.v;
    let xs = list_of(v, page);
    let p = xs.get(3).map(|&l| list_of(v, l)).unwrap_or_default();
    let mut resolved: FxHashMap<u32, ValueId> = FxHashMap::default();
    for e in xs.get(4).map(|&l| list_of(v, l)).unwrap_or_default() {
        let ys = list_of(v, e);
        if let (Some(&h), Some(&d)) = (ys.first(), ys.get(1)) {
            resolved.insert(u32::try_from(int_of(v, h)).unwrap_or(0), d);
        }
    }
    let space = resolved.values().any(|&d| {
        matches!(
            list_of(v, d).first().map(|&k| str_of(v, k)).as_deref(),
            Some("iwon" | "fake")
        )
    });
    // the fonts of the forms the page may ship too
    let mut all: BTreeSet<u32> = ids.iter().copied().collect();
    all.extend(form_fonts(r)?);
    let all: Vec<u32> = all.into_iter().collect();
    let mut fonts = fonts_for(r, &all, space)?;
    // an included PDF's fonts replaced by the map's (`copyFont` off):
    // the files the images ask for, found where they were made
    image_fonts(r, &mut fonts)?;
    let margins = [
        r.param("pdflinkmargin")?,
        r.param("pdfdestmargin")?,
        r.param("pdfthreadmargin")?,
    ];
    let marks = mark_events(v, &bx, &resolved, side);
    page_allocs(r, ids, &bx, &side.lazy, &fonts, &side.whats, marks)?;
    let pictures = images_shown(r, &side.whats)?;
    ship_apart(r, page, &p, bx, side, &resolved, fonts, margins, pictures)
}

/// The page's whatsits as the writer asks for them: a form's from the
/// forms' table, the page's from its data.
fn page_whatsit(v: &Values, forms: &Forms, whats: &PageWhats, h: u32) -> Option<Whatsit> {
    if h >= FORM_HANDLES {
        return forms.whats.get(&h).cloned();
    }
    whats.get(v, h)
}

/// A page's whatsits by handle ([`PagePiece::whats`]): their values, each
/// decoded where the writer asks for it ([`whatsit`]; a `\special` from
/// its node's value), and the object numbers they name, found once where
/// the page shipped ([`apart_names`]). Kept decoded, a page's whatsits
/// took 230 MB of the `TikZ` manual's at -j1 at 660 s, most of it the
/// map's nodes.
#[derive(Default)]
struct PageWhats {
    /// By handle: the value, and whether it is a `\special`'s node.
    at: Box<[(u32, ValueId, bool)]>,
    /// The numbers TeX numbered they name ([`what_objnum`]), by handle.
    named: Box<[u64]>,
    /// The read-time numbers they name ([`rel_objnum`]), sorted, once
    /// each.
    rels: Box<[u64]>,
}

impl PageWhats {
    /// Of `xs` (handle, value, a `\special`'s node), those the writer
    /// sees.
    fn new(v: &Values, mut xs: Vec<(u32, ValueId, bool)>) -> Self {
        xs.sort_unstable_by_key(|e| e.0);
        let mut named = Vec::new();
        let mut rels = Vec::new();
        xs.retain(|&(_, x, special)| {
            let Some(w) = Self::decode(v, x, special) else {
                return false;
            };
            named.extend(what_objnum(&w));
            rels.extend(rel_objnum(&w));
            true
        });
        rels.sort_unstable();
        rels.dedup();
        PageWhats {
            at: xs.into(),
            named: named.into(),
            rels: rels.into(),
        }
    }

    fn decode(v: &Values, x: ValueId, special: bool) -> Option<Whatsit> {
        if !special {
            return whatsit(v, x);
        }
        let ys = list_of(v, x);
        (ys.first().map(|&k| str_of(v, k)).as_deref() == Some("special")).then(|| {
            Whatsit::Special(bytes_of(
                &ys.get(1).map(|&s| str_of(v, s)).unwrap_or_default(),
            ))
        })
    }

    fn get(&self, v: &Values, h: u32) -> Option<Whatsit> {
        let i = self.at.binary_search_by_key(&h, |e| e.0).ok()?;
        let (_, x, special) = self.at[i];
        Self::decode(v, x, special)
    }

    /// Every one, by handle.
    fn each<'a>(&'a self, v: &'a Values) -> impl Iterator<Item = Whatsit> + 'a {
        self.at
            .iter()
            .filter_map(move |&(_, x, special)| Self::decode(v, x, special))
    }
}

/// The page's parameters on `st`, as the fold's step sets them.
fn set_page_params(v: &Values, st: &mut PdfState, params: &[ValueId], margins: [i32; 3]) {
    page_params(v, st.params_mut(), params);
    let pm = st.params_mut();
    pm.link_margin = margins[0];
    pm.dest_margin = margins[1];
    pm.thread_margin = margins[2];
}

/// The page's write side (spec: what TeX needs runs every round): its
/// [`PagePiece`] (the box, its fonts, whatsits and parameters) kept for
/// its PDF side, its key put in the line where it shipped, and that PDF
/// side placed as a child ([`PdfPage`], run once the loop-backs settle):
/// the box decoded into the content stream, compressed, the record the
/// link places.
#[allow(clippy::too_many_arguments)]
fn ship_apart(
    r: &mut Run<'_, '_>,
    page_v: ValueId,
    p: &[ValueId],
    bx: BoxNode,
    side: &Side,
    resolved: &FxHashMap<u32, ValueId>,
    fonts: Fonts,
    margins: [i32; 3],
    pictures: u64,
) -> R<()> {
    let v = r.v;
    let (side_lazy, side_whats) = (&side.lazy, &side.whats);
    let mut whats: Vec<(u32, ValueId, bool)> = Vec::new();
    for (&h, &d) in resolved {
        whats.push((h, d, false));
    }
    for (h, &w) in side_whats.iter().enumerate() {
        let Ok(h) = u32::try_from(h) else { break };
        if resolved.contains_key(&h) {
            continue;
        }
        whats.push((h, w, true));
    }
    let whats = PageWhats::new(v, whats);
    let wparams = writer_params(r)?;
    let base_in = base_inputs(r)?;
    let mut pc = PagePiece {
        words: Box::default(),
        inst: v.instance(),
        wparams,
        params: p.to_vec(),
        margins,
        whats,
        fonts,
        bx: Mutex::new(PageBox {
            bx,
            filled: None,
            saved: Vec::new(),
        }),
        page: page_v,
        lazy: side_lazy.clone(),
        bases: crate::nodes::sealed_bases(side),
        pieces: {
            let mut ps: Vec<i64> = side_lazy
                .iter()
                .filter_map(|&l| crate::nodes::sealed_of(v, l))
                .map(|s| s.piece)
                .collect();
            ps.sort_unstable();
            ps.dedup();
            ps
        },
        places: r.sealed.places(),
        pj: r.page_nth(),
        node: i64::from_ne_bytes(r.cx.node().raw().to_ne_bytes()),
        brk: r
            .fin
            .as_ref()
            .and_then(|c| c.brk)
            .filter(|b| b.2)
            .map(|b| (b.0, b.1)),
        base_in,
    };
    // the key: what the piece is made of, by the values' identities
    // (interned: equal values, equal ids), not by their bytes
    // (by their ids as every store holding them at their places has them,
    // `Values::stable_raw`: a graph loaded into another store,
    // `crate::api::Build::load`, makes the key the page had)
    let sid = |x: Option<ValueId>| x.map_or(0, |x| v.stable_raw(x));
    let maps = sid(r.get_loc(crate::fields::cell::PDF_MAPS)?);
    let pdfmap = sid(r.font_file("pdftex.map")?);
    let b = &pc.base_in;
    let mut words = vec![
        v.stable_raw(page_v),
        u64::from(!b.first),
        phitex_defuse::hash_bytes(0, b.date.as_bytes()),
        phitex_defuse::hash_bytes(0, b.jobname.as_bytes()),
        sid(b.g2u),
        sid(b.stacks),
        maps,
        pdfmap,
        u64::from(pc.fonts.space.is_some()),
        // (not the page's index in the chain: the record is placed by
        // the link, its objects numbered there, so a page an earlier
        // page moved is the same page and keeps its record)
        pc.brk.map_or(0, |b| b.0.cast_unsigned()),
        pc.brk.map_or(u64::MAX, |b| b.1.cast_unsigned()),
        // (the fonts as the writer gets them, the files the images ask
        // for among them: a run that read other ones writes another page)
        pc.fonts.digest(),
        u64::from(pc.fonts.ps.is_some()),
        // (the pictures it shows: their bytes, which its content stream
        // does not hold, a page showing another picture of the same size
        // being another page to a viewer)
        pictures,
    ];
    words.extend(pc.margins.iter().map(|&m| u64::from(m.cast_unsigned())));
    // (where its sealed lines' units are read: a page whose window moved
    // is another piece, `crate::pages::seal`)
    if let Some((after, to, at)) = &pc.places {
        words.push(after.map_or(u64::MAX, i64::cast_unsigned));
        words.push(to.cast_unsigned());
        words.extend(
            at.iter()
                .flat_map(|&(p, i)| [p.cast_unsigned(), u64::from(i)]),
        );
    }
    words.extend(pc.wparams.iter().map(|&m| u64::from(m.cast_unsigned())));
    let key = phitex_defuse::hash_words(0x7067_7069_6563_6531, &words).max(1);
    pc.words = words.into();
    let key = keep_piece(pc, key);
    // the page's place in the file: its record in the line, where it
    // shipped; the link numbers its objects after every record before
    // it and before every one after
    let k = v.int(i64::from_ne_bytes(key.to_ne_bytes()));
    line_push(r, k);
    let op = r.ops.pdfpage;
    r.kid(op, vec![k]);
    Ok(())
}

/// Page `pc` kept for the link under the hash of what it is (`key`), or
/// the next free key it probes on to where another page holds that:
/// equal keys, equal pages ([`PagePiece::words`], its date, jobname and
/// fonts compared whole). The key it is under.
fn keep_piece(pc: PagePiece, mut key: u64) -> u64 {
    let mut m = pieces().locked();
    let inst = pc.inst;
    loop {
        match m.get(&(inst, key)) {
            None => {
                m.insert((inst, key), Arc::new(pc));
                return key;
            }
            Some(o)
                if o.words == pc.words
                    && o.base_in.date == pc.base_in.date
                    && o.base_in.jobname == pc.base_in.jobname
                    && o.fonts.same_as(&pc.fonts) =>
            {
                return key;
            }
            Some(_) => key = phitex_defuse::hash_words(key, &[1]).max(1),
        }
    }
}

/// Page `pc`'s PDF side ([`PdfPage`]), its box `bx` (its sealed lines
/// filled in, [`with_page_box`]): written once, apart, on a writer of its own
/// as the link's stands between two pages ([`base_fold`]), its record
/// kept for the link (a page whose record is not placed as it is is
/// shipped again by the link, whose error is the job's,
/// [`Linked::errors`]).
/// With `tap`, also the page's glyphs as its writer shows them
/// (`crate::origins::Recorder`).
fn write_page_with(
    v: &Values,
    pc: &PagePiece,
    bx: &BoxNode,
    tap: bool,
) -> (Made, Option<crate::origins::PageGlyphs>) {
    let Fold { mut st, forms } = base_fold(v, &pc.base_in, &pc.fonts, &pc.params, pc.wparams);
    let out = tap.then(|| {
        let (r, out) = crate::origins::Recorder::new();
        st.set_tap(Some(Box::new(r)));
        out
    });
    set_writer_params(&mut st, pc.wparams);
    set_page_params(v, &mut st, &pc.params, pc.margins);
    let base = st.fonts_used();
    // (the objects TeX numbered before the page that its whatsits
    // name, a link's, an annotation's: numbered here first, so that
    // the page's own objects come after them and the record keeps
    // their numbers as names, mapping only its own; on a writer that
    // starts from fewer objects a link's number was taken for one of
    // the page's own, and the replay renumbered the link)
    // (the read-time numbers only its bytes name: named after
    // those, [`apart_names`])
    // (named past the objects the writer it starts from made too,
    // [`base_fold`]: a name one of those has is scheduled there, and
    // the line's number of the same object is not)
    let floor = st.objects_numbered();
    let (named, aliases) = apart_names(&pc.whats, floor);
    while st.objects_numbered() < (named.max(floor) + aliases.len()).min(1 << 24) {
        st.new_objnum();
    }
    let local: Reloc = aliases.iter().map(|&(p, t)| (t, p)).collect();
    let (res, rec) = {
        let mut wh = |h: u32, _leaders: bool| {
            page_whatsit(v, &forms, &pc.whats, h).map(|w| relocated(w, &local))
        };
        st.ship_recorded(bx, &pc.fonts, &mut wh)
    };
    let _ = res.err();
    drop(st.set_tap(None));
    let g = out.and_then(|o| o.locked().take());
    ((rec, base, floor), g)
}

/// A page's PDF side (`[key]`, the [`PagePiece`] its finisher kept):
/// [`write_page_with`], so that the pages' content streams are compressed in
/// parallel before the link places them (the link writes a page whose
/// record is not made yet itself: it never waits for these). Final
/// (`Operation::final_only`): it runs once the loop-backs settle, and
/// nothing it does feeds one.
pub(crate) struct PdfPage {
    /// Origins are made: each page's glyphs kept by its identity.
    pub(crate) origins: Arc<std::sync::atomic::AtomicBool>,
    /// The evaluation streams its pages (`crate::exec::Progress::set_streaming`):
    /// a page's PDF side runs as soon as its page is shipped, and the page
    /// wanted is told as a PDF of its own ([`page_alone`]).
    pub(crate) stream: Arc<std::sync::atomic::AtomicBool>,
    /// The progress the build watches now (`Ops::watch`): the pages told.
    pub(crate) watch: Arc<std::sync::RwLock<Option<crate::exec::Watch>>>,
    /// The read-time commands kept for the pages streamed (`Ops::stream_objs`).
    pub(crate) objs: Arc<Mutex<StreamObjs>>,
    /// The document files cut (`Ops::docs`): a page streamed is matched
    /// against them when its origins are asked
    /// (`crate::origins::StreamedOrigins`).
    pub(crate) docs: crate::api::DocFiles,
}

/// The keys of the pages a run shipped ([`PagePiece`]s, in its shipouts'
/// order), defined by that run and read by its [`PdfPage`] children,
/// whose argument is their place in the list: a child's identity is
/// the shipout's place, never the page's content.
pub(crate) const PAGE_KEYS: &str = "pdf:pagekeys";

impl phitex_defuse::Operation for PdfPage {
    fn name(&self) -> &'static str {
        "pdfpage"
    }
    /// A pass's writer: runs once the line is quiet, once a pass; while
    /// the evaluation streams its pages, as soon as its page is shipped.
    fn final_only(&self) -> bool {
        !self.stream.load(std::sync::atomic::Ordering::Relaxed)
    }
    fn contributes(
        &self,
        _: &[ValueId],
        v: &phitex_defuse::Values,
        f: phitex_defuse::Field,
    ) -> bool {
        !crate::pages::from_pieces(v, f)
    }
    #[allow(clippy::too_many_lines)]
    fn run(&self, cx: &mut phitex_defuse::Ctx<'_>) -> Result<ValueId, phitex_defuse::Stop> {
        let _nt = crate::exec::NodeTimer::new(self.name(), cx.node().raw());
        let v = cx.values();
        let Some(i) = cx
            .args()
            .first()
            .and_then(|&x| v.as_int(x))
            .and_then(|i| usize::try_from(i).ok())
        else {
            return Ok(ValueId::UNIT);
        };
        // (its own key only: a shipout of the same run elsewhere in the
        // list changing leaves it standing)
        let p = cx.path(&[phitex_defuse::Step::Index(
            u32::try_from(i).unwrap_or(u32::MAX),
        )]);
        let Some((kx, k)) = cx
            .read_path(v.field(PAGE_KEYS), p)?
            .and_then(|x| Some((x, v.as_int(x)?)))
        else {
            return Ok(ValueId::UNIT);
        };
        let key = u64::from_ne_bytes(k.to_ne_bytes());
        let pc = pieces().locked().get(&(v.instance(), key)).cloned();
        // (its sealed lines from their pieces' units, read whole: the
        // page's writer reads its lines, `crate::pages::seal`)
        let Some(pc) = pc else {
            return Ok(ValueId::UNIT);
        };
        let units = sealed_units(cx, &pc)?;
        let mut line = |s: &crate::nodes::Sealed| line_of(v, &units, s);
        if let Some(h) = lines_key(&pc, &units) {
            // (origins on: kept by the page's identity in the link,
            // `Linked::shown`)
            let glyphs = self
                .origins
                .load(std::sync::atomic::Ordering::Relaxed)
                .then(|| shown_id(v, kx, Some(&h)));
            // (and the pieces its lines came from: a source place's page
            // found without matching, `Build::pages_of_source`)
            if let Some(id) = glyphs {
                crate::origins::keep_pieces(v.instance(), id, &pc.pieces);
            }
            record_of(v, key, &pc, &h, &mut line, glyphs);
            // (streamed: the page told, as `Build::pages` would name it,
            // with its PDF alone, unless it was told so last)
            if self.stream.load(std::sync::atomic::Ordering::Relaxed) {
                let progress = self
                    .watch
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .as_ref()
                    .map(|w| w.progress.clone());
                let id = (
                    pc.node.cast_unsigned(),
                    u32::try_from(i).unwrap_or(u32::MAX),
                );
                if let Some(p) = progress.filter(|p| p.streams())
                    && let Some(k) = p.page_of(id.0, id.1)
                {
                    // (its colour stack commands in the order its walk meets
                    // them, which the pages after it begin from: a page is
                    // exact only where every page before it is known, its
                    // file begun from the colours they leave it; not its
                    // record's stacks, a walk that stops at an object the
                    // page's own writer lacks)
                    // (a page with none: its box not made for them)
                    let colors = pc
                        .whats
                        .each(v)
                        .any(|w| matches!(w, Whatsit::ColorStack(..)));
                    let ops = if colors {
                        with_page_box(v, &pc, &h, &mut line, |bx| {
                            color_ops(v, &pc.whats, &bx.list)
                        })
                    } else {
                        Some(Vec::new())
                    };
                    if let Some(ops) = ops {
                        if crate::exec::obs_flag!("PHITEX_STREAM_TRACE") {
                            eprintln!("stream: page {k} colour commands {}", ops.len());
                        }
                        p.page_colors(id, ops, v);
                    }
                    let shown = v.int(shown_id(v, kx, Some(&h)).cast_signed());
                    let hash = phitex_defuse::hash_words(0x7061_6765, &[v.digest(shown)]);
                    cx.told_outside();
                    // (its glyphs, kept as its writer showed them: its
                    // origins made only when asked, while the build goes on)
                    let origins = glyphs.and_then(|g| {
                        crate::origins::StreamedOrigins::of(
                            v.instance(),
                            g,
                            &self.docs,
                            p.document(),
                            false,
                        )
                    });
                    p.stream_page(k, hash, (cx.node().raw(), id), origins, Some(v), |start, last| {
                        let t0 = std::time::Instant::now();
                        let none = crate::exec::ColorStart::new();
                        let (pdf, exact, file) = match page_alone(
                            v,
                            kx,
                            &pc,
                            &units,
                            &self.objs,
                            start.unwrap_or(&none),
                            hash,
                            last,
                        )? {
                            PageFile::Same => return Some(crate::exec::Made::Same),
                            PageFile::File(pdf, exact, file) => (pdf, exact, file),
                        };
                        if crate::exec::obs_flag!("PHITEX_STREAM_TRACE") {
                            eprintln!(
                                "stream: page {k} exact {exact}, {} bytes, {} commands kept, evaluation {}, {:.2} ms",
                                pdf.len(),
                                self.objs.locked().len(),
                                p.evaluation(),
                                t0.elapsed().as_secs_f64() * 1e3
                            );
                            eprintln!(
                                "stream: memo (fonts made, found; images made, found) {:?}",
                                phitex_pdf::StreamMemo::counts()
                            );
                            // (`PHITEX_STREAM_DUMP=<dir>`: each page's file kept there)
                            if let Some(d) = std::env::var_os("PHITEX_STREAM_DUMP") {
                                let f = std::path::Path::new(&d)
                                    .join(format!("e{}-p{k}.pdf", p.evaluation()));
                                let _ = std::fs::write(f, &pdf);
                            }
                        }
                        // (made before the pages before it are known: made
                        // again from the colours they carry in, once known,
                        // on these values, `Progress::page_colors`)
                        let remake: Option<crate::exec::Remake> = start.is_none().then(|| {
                            let (pc, units, objs) = (pc.clone(), units.clone(), self.objs.clone());
                            let epoch = v.epoch();
                            Box::new(move |v: Option<&Values>, start: &crate::exec::ColorStart| {
                                let v = v?;
                                if v.epoch() != epoch {
                                    return None;
                                }
                                match page_alone(
                                    v, kx, &pc, &units, &objs, start, hash, None,
                                )? {
                                    PageFile::File(pdf, exact, _) => Some((pdf, exact)),
                                    PageFile::Same => None,
                                }
                            }) as crate::exec::Remake
                        });
                        Some(crate::exec::Made::File(pdf, exact, remake, file))
                    });
                }
            }
        }

        Ok(ValueId::UNIT)
    }
}

/// A page's file of its own ([`page_alone`]): the one told last, its key
/// the same; or the file, whether exact, and its key.
pub(crate) enum PageFile {
    Same,
    File(Vec<u8>, bool, u64),
}

/// Page `kx` (its key, as the line holds it: [`XPAGES`]) as a PDF file
/// of its own, and whether it draws the page exactly as the build's file
/// will: the link ([`link`]) of a line of the read-time commands whose
/// objects the page names, followed through what those objects name in
/// turn ([`StreamObjs`]), then the page; each command's object numbered
/// as TeX numbered it, and the page's own objects past every number it
/// names, so that a number in its bytes (`\pdfpageresources`' `12 0 R`)
/// names the object it names in the build's file or none. Exact where
/// every object it draws with (an image, a form, an object its resources
/// name, followed) was made and complete when it shipped, each on its
/// number. Not exact (a `\pdfobj reserveobjnum` filled later, pgf's
/// graphics states, patterns and shadings written at the document's
/// end): drawn all the same, the names of what it lacks left without an
/// object (a viewer draws without them: `phitex_render`). None where the
/// writer could not write it alone. `ident`: the page's identity; the
/// file whose key ([`PageFile`]) is `last` not made again.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(crate) fn page_alone(
    v: &Values,
    kx: ValueId,
    pc: &PagePiece,
    units: &FxHashMap<i64, ValueId>,
    objs: &Mutex<StreamObjs>,
    colors: &crate::exec::ColorStart,
    ident: u64,
    last: Option<u64>,
) -> Option<PageFile> {
    let mut params = PdfParams::default();
    page_params(v, &mut params, &pc.params);
    // (what of its content can name its resources: its literals' and
    // specials' texts, its colours' and those it begins from; TeX's own
    // text, rules, images and forms name only what the writer names for
    // them)
    let whats: Vec<Whatsit> = pc.whats.each(v).collect();
    let drawn = drawn_words(v, pc, &whats, colors);
    let (need, mut named, rels, dicts) = page_names(&whats, &params, &drawn);
    let found = objs
        .locked()
        .closure(&need, &dicts, &content_names(&drawn), &rels);
    if crate::exec::obs_flag!("PHITEX_STREAM_TRACE") {
        let o = objs.locked();
        let mut kinds = std::collections::BTreeMap::<String, usize>::new();
        for (k, ..) in &found.cmds {
            let kd = o.by_key.get(k).map_or(ClaimKind::Other, |c| c.kind);
            *kinds.entry(format!("{kd:?}")).or_default() += 1;
        }
        eprintln!(
            "stream: page {} closure: need {} (whatsits {}), named {}, rels {}; commands {} {kinds:?}",
            pc.pj,
            need.len(),
            whats
                .iter()
                .filter(|w| matches!(
                    w,
                    Whatsit::RefObj(_) | Whatsit::RefXForm(_) | Whatsit::RefXImage(_)
                ))
                .count(),
            named.len(),
            rels.len(),
            found.cmds.len()
        );
    }
    // (the file's key: the page, the colours it begins from, the
    // commands it takes and what they are made of; the file told last of
    // the same key not made again, a later pass's page as the last's)
    let key = {
        use std::hash::{Hash, Hasher};
        let mut h = phitex_defuse::FxHasher::default();
        (ident, colors, found.complete, &found.missing).hash(&mut h);
        for c in &found.cmds {
            (c.0, c.2, c.4).hash(&mut h);
        }
        h.finish()
    };
    if last == Some(key) {
        return Some(PageFile::Same);
    }
    named.extend(&need);
    named.extend(&found.named);
    let floor = named
        .iter()
        .copied()
        .filter(|&n| n > 0 && n & crate::pdfprim::REL == 0)
        .max()
        .map_or(0, |n| usize::try_from(n).unwrap_or(0));
    if floor > STREAM_FLOOR_MAX {
        return None;
    }
    let mut line: Vec<ValueId> = Vec::with_capacity(found.cmds.len() + 1);
    let cmds: CmdMemo = Mutex::default();
    {
        let mut m = cmds.locked();
        for (key, serial, rt, cmd, _) in &found.cmds {
            let mut e = vec![
                v.str("cmd"),
                v.int(*key),
                v.int(i64::from_ne_bytes(serial.to_ne_bytes())),
            ];
            if let Some(rt) = rt {
                e.push(v.int(*rt));
            }
            line.push(v.list(e));
            m.insert(*serial, cmd.clone());
        }
    }
    line.push(kx);
    let f = EndFields {
        // (the date and name the page's record was written with, its
        // writer's parameters: the record replayed, not its box shipped
        // again, `PdfState::replay_page`)
        date: pc.base_in.date.clone(),
        jobname: pc.base_in.jobname.clone(),
        g2u: None,
        fonts: Vec::new(),
        seed: Vec::new(),
        info_omit_date: 0,
        omit_charset: 0,
        omit_info_dict: 0,
        suppress_ptex_info: 0,
        ptex_use_underscore: 0,
        pk_resolution: params.pk_resolution,
        origins: false,
        pngs: None,
        threads: 1,
        keep: false,
    };
    let mut alone = Alone {
        base: &pc.base_in,
        fonts: &pc.fonts,
        colors,
        floor,
        missing: found
            .missing
            .iter()
            .filter_map(|&n| usize::try_from(n).ok())
            .collect(),
        bare: false,
        landed: std::cell::Cell::new(true),
        memo: objs.locked().memo.clone(),
    };
    // (a page its writer cannot write so, an object it draws with or
    // names the file has not as the writer wants it: written again with
    // none of them, its text, rules and colours, not exact)
    for bare in [false, true] {
        alone.bare = bare;
        let l = link(v, &f, &line, units, None, &cmds, false, Some(&alone));
        if l.errors.is_empty() && l.fail.is_none() {
            let pdf = l.layout?.exact().ok().map(|b| b.as_ref().clone())?;
            if crate::exec::obs_flag!("PHITEX_STREAM_TRACE") {
                eprintln!(
                    "stream: page {} bare {bare} complete {} landed {} missing {:?} needs {:?}",
                    pc.pj,
                    found.complete,
                    alone.landed.get(),
                    found.missing,
                    found.cmds.iter().map(|c| c.2).collect::<Vec<_>>()
                );
            }
            return Some(PageFile::File(
                pdf,
                !bare && found.complete && alone.landed.get(),
                key,
            ));
        }
        if crate::exec::obs_flag!("PHITEX_STREAM_TRACE") {
            eprintln!(
                "stream: page {} not written alone{}: {:?} {:?}",
                pc.pj,
                if bare { " without its objects" } else { "" },
                l.errors.iter().map(|e| e.0.to_string()).collect::<Vec<_>>(),
                l.fail.as_ref().map(ToString::to_string)
            );
        }
    }
    None
}

/// The words of page `pc`'s content that can name objects of its
/// resources ([`resource_refs`]): its literals' and specials' texts, its
/// colour stack commands', those of the colours it begins from (`colors`)
/// and of the colour stacks made before it, which its start writes.
fn drawn_words(
    v: &Values,
    pc: &PagePiece,
    whats: &[Whatsit],
    colors: &crate::exec::ColorStart,
) -> Vec<u8> {
    let mut out = Vec::new();
    let mut put = |t: &[u8]| {
        out.extend_from_slice(t);
        out.push(b' ');
    };
    for w in whats {
        match w {
            Whatsit::Special(t)
            | Whatsit::Literal(_, t)
            | Whatsit::ColorStack(
                _,
                phitex_pdf::ColorStackCmd::Push(t) | phitex_pdf::ColorStackCmd::Set(t),
            ) => put(t),
            _ => {}
        }
    }
    for (_, below, cur) in colors {
        for t in below.iter().chain(std::iter::once(cur)).flatten() {
            put(t);
        }
    }
    for s in pc.base_in.stacks.map(|x| list_of(v, x)).unwrap_or_default() {
        if let Some(&t) = list_of(v, s).get(2) {
            put(&bytes_of(&str_of(v, t)));
        }
    }
    out
}

/// The object numbers page `pc` (its parameters `params`, its content
/// `content`) names: those it draws with (its images, forms and objects;
/// of those its resources name, the kinds its content draws with), those
/// it only names (its literals', links' and annotations' texts, its
/// attributes), its links' and annotations' read-time ones
/// ([`crate::pdfprim::REL`]), and of those it draws with, the resource
/// dictionaries of their own whose entries its content names
/// ([`resource_refs`]).
fn page_names(
    whats: &[Whatsit],
    params: &PdfParams,
    content: &[u8],
) -> (Vec<i64>, Vec<i64>, Vec<i64>, Vec<i64>) {
    let mut need: Vec<i64> = Vec::new();
    let mut named: Vec<i64> = Vec::new();
    let mut rels: Vec<i64> = Vec::new();
    let mut dicts: Vec<i64> = Vec::new();
    for w in whats {
        match w {
            Whatsit::RefObj(n) | Whatsit::RefXForm(n) | Whatsit::RefXImage(n) => {
                need.push(i64::try_from(*n).unwrap_or(i64::MAX));
            }
            Whatsit::StartLink { objnum, attr, .. } => {
                let n = objnum.cast_signed();
                if is_rel(*objnum) {
                    rels.push(n);
                } else {
                    named.push(n);
                }
                refs_in(attr.as_deref().unwrap_or_default(), &mut named);
            }
            Whatsit::Annot { objnum, data, .. } => {
                let n = objnum.cast_signed();
                if is_rel(*objnum) {
                    rels.push(n);
                } else {
                    named.push(n);
                }
                refs_in(data, &mut named);
            }
            Whatsit::Special(t) | Whatsit::Literal(_, t) => refs_in(t, &mut named),
            _ => {}
        }
    }
    // (of the objects its resources name, those of the kinds its content
    // draws with: pgf names its graphics states, patterns and shadings on
    // every page, a page drawing with none of them does not need them)
    // (and of those, a dictionary of its own: its entries the content
    // names, [`StreamObjs::closure`])
    if let Some(t) = &params.page_resources {
        resource_refs(t, content, true, &mut need, &mut named, &mut dicts);
    }
    for t in [&params.page_attr, &params.pages_attr]
        .into_iter()
        .flatten()
    {
        refs_in(t, &mut named);
    }
    (need, named, rels, dicts)
}

/// The colour stack commands of a page of `list` (its whatsits `whats`)
/// in the order its walk meets them (boxes, leaders' boxes; a form's are
/// the form stacks', `\pdfrefxform` not followed).
fn color_ops(v: &Values, whats: &PageWhats, list: &[Node]) -> Vec<crate::exec::ColorOp> {
    fn walk(v: &Values, whats: &PageWhats, list: &[Node], out: &mut Vec<crate::exec::ColorOp>) {
        for n in list {
            match n {
                Node::Box(b) => walk(v, whats, &b.list, out),
                Node::Glue(g) => {
                    if let Some(x) = g.leader.as_deref() {
                        walk(v, whats, std::slice::from_ref(x), out);
                    }
                }
                Node::Whatsit(h, _) => {
                    if let Some(Whatsit::ColorStack(s, c)) = whats.get(v, *h) {
                        out.push((s, c));
                    }
                }
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(v, whats, list, &mut out);
    out
}

/// The highest object number a page's file of its own is numbered up to
/// ([`page_alone`]): one past it, the page is not streamed (its file's
/// cross-reference section would hold that many entries).
const STREAM_FLOOR_MAX: usize = 1 << 20;

/// How a page's file of its own is linked ([`page_alone`]): the writer
/// starts from the page's tables ([`base_tables`]), each command's object
/// is given TeX's number, the page's own numbered past `floor`.
struct Alone<'a> {
    base: &'a BaseIn,
    fonts: &'a Fonts,
    /// Where its colour stacks begin (the pages before it left them so).
    colors: &'a crate::exec::ColorStart,
    floor: usize,
    /// Written with none of the objects it names: no image, form, object,
    /// annotation, link or thread.
    bare: bool,
    /// The images and forms it names that the file lacks: left out (a
    /// form or image the writer cannot find stops the page).
    missing: FxHashSet<usize>,
    /// Every command's object got TeX's number.
    landed: std::cell::Cell<bool>,
    /// The fonts' programs and images' streams of the pages' files
    /// ([`StreamObjs::memo`]).
    memo: Arc<phitex_pdf::StreamMemo>,
}

impl Alone<'_> {
    /// Whether whatsit `w` is written: not an image or form the file
    /// lacks, nor, written bare, anything naming an object.
    fn keeps(&self, w: &Whatsit) -> bool {
        match w {
            Whatsit::RefXImage(n) | Whatsit::RefXForm(n) => !self.bare && !self.missing.contains(n),
            Whatsit::RefObj(_)
            | Whatsit::Annot { .. }
            | Whatsit::StartLink { .. }
            | Whatsit::EndLink
            | Whatsit::Thread { .. }
            | Whatsit::EndThread => !self.bare,
            _ => true,
        }
    }
}

/// Objects numbered on `st`, none written, up to `n`.
fn pad_objects(st: &mut PdfState, n: usize) {
    while st.objects_numbered() < n.min(STREAM_FLOOR_MAX) {
        st.new_objnum();
    }
}

/// The objects resource dictionary text `t` (`\pdfpageresources`, a
/// form's resources: the inside of its `/Resources`) names, by the kind of
/// resource they are under (`/ExtGState`, `/Pattern`, ...): those of a
/// kind content stream `c` draws with added to `need` (an operator that
/// takes one: `gs`, `sh`, `scn`, `cs`, `Do`, `BDC`, `Tf`; a string's text
/// that looks like one counts too), the others to `named`. Of a kind
/// drawn with, an entry the content names not (`/ExtGState << /a 5 0 R >>`
/// where it shows no `/a`) is only named; a kind's dictionary that is an
/// object of its own (`/ExtGState 5 0 R`) is needed, and in `dicts` too:
/// of its entries, those the content names ([`ContentNames`]). `known`:
/// `c` is the whole content (else, empty, every kind and entry is drawn
/// with, to be safe).
fn resource_refs(
    t: &[u8],
    c: &[u8],
    known: bool,
    need: &mut Vec<i64>,
    named: &mut Vec<i64>,
    dicts: &mut Vec<i64>,
) {
    let ops: FxHashSet<&[u8]> = c
        .split(|b| b.is_ascii_whitespace() || b"[]<>()/".contains(b))
        .filter(|w| !w.is_empty())
        .collect();
    // (a page whose content was not kept, one not written as plain text
    // and rules: every kind drawn with, to be safe)
    let all = !known;
    let uses = |kind: &[u8]| -> bool {
        let has = |o: &[u8]| all || ops.contains(o);
        match kind {
            b"ExtGState" => has(b"gs"),
            b"Shading" => has(b"sh") || has(b"scn") || has(b"SCN"),
            b"Pattern" => has(b"scn") || has(b"SCN"),
            b"ColorSpace" => has(b"cs") || has(b"CS"),
            b"XObject" => has(b"Do"),
            b"Properties" => has(b"BDC") || has(b"DP"),
            b"Font" => has(b"Tf"),
            // (an entry of no kind a content stream names: drawn with, to be safe)
            _ => true,
        }
    };
    // (the words, the dictionaries' and arrays' brackets apart)
    let mut words: Vec<&[u8]> = Vec::new();
    let mut i = 0;
    while i < t.len() {
        let b = t[i];
        if b.is_ascii_whitespace() {
            i += 1;
        } else if t[i..].starts_with(b"<<") || t[i..].starts_with(b">>") {
            words.push(&t[i..i + 2]);
            i += 2;
        } else if b"[]".contains(&b) {
            words.push(&t[i..=i]);
            i += 1;
        } else {
            let j = t[i + 1..]
                .iter()
                .position(|&c| c.is_ascii_whitespace() || b"[]<>/()".contains(&c))
                .map_or(t.len(), |k| i + 1 + k);
            words.push(&t[i..j]);
            i = j;
        }
    }
    // (the kind, at the top; the entry of the kind's dictionary, below)
    let (mut depth, mut kind, mut entry): (i32, &[u8], &[u8]) = (0, b"", b"");
    for (k, w) in words.iter().enumerate() {
        match *w {
            b"<<" | b"[" => depth += 1,
            b">>" | b"]" => depth -= 1,
            _ if depth == 0 && w.first() == Some(&b'/') => {
                (kind, entry) = (&w[1..], b"");
            }
            _ if depth == 1 && w.first() == Some(&b'/') && words[k - 1] != b"[" => {
                entry = &w[1..];
            }
            b"R" if k >= 2
                && words[k - 1].iter().all(u8::is_ascii_digit)
                && let Some(n) = std::str::from_utf8(words[k - 2])
                    .ok()
                    .and_then(|s| s.parse::<i64>().ok()) =>
            {
                let named_here = all || depth == 0 || ops.contains(entry);
                if uses(kind) && named_here {
                    need.push(n);
                    if depth == 0 && known && is_kind(kind) {
                        dicts.push(n);
                    }
                } else {
                    named.push(n);
                }
            }
            _ => {}
        }
    }
}

/// Whether `kind` is a kind of resource whose dictionary's entries a
/// content stream names (`/ExtGState`, `/Pattern`, ...).
fn is_kind(kind: &[u8]) -> bool {
    matches!(
        kind,
        b"ExtGState"
            | b"Shading"
            | b"Pattern"
            | b"ColorSpace"
            | b"XObject"
            | b"Properties"
            | b"Font"
    )
}

/// The names a content stream shows (`/a gs`: `a`), its words but for
/// the brackets and slashes: an entry of a resource dictionary not among
/// them is not drawn with ([`resource_refs`], [`StreamObjs::closure`]).
type ContentNames = Arc<FxHashSet<Vec<u8>>>;

/// [`ContentNames`] of content `c`.
fn content_names(c: &[u8]) -> ContentNames {
    Arc::new(
        c.split(|b| b.is_ascii_whitespace() || b"[]<>()/".contains(b))
            .filter(|w| !w.is_empty())
            .map(<[u8]>::to_vec)
            .collect(),
    )
}

/// A dictionary's entries, each with the objects its value names
/// ([`dict_entries`]).
type DictEntries = Vec<(Vec<u8>, Vec<i64>)>;

/// The entries of dictionary text `t` (`<< /a 5 0 R /b << /G 6 0 R >> >>`)
/// and the objects each names: none where `t` is not one dictionary.
fn dict_entries(t: &[u8]) -> Option<DictEntries> {
    let t = t.trim_ascii();
    let inner = t.strip_prefix(b"<<")?.strip_suffix(b">>")?;
    let mut out: DictEntries = Vec::new();
    let (mut depth, mut i, mut start) = (0i32, 0usize, None::<(Vec<u8>, usize)>);
    let close = |out: &mut DictEntries, s: Option<(Vec<u8>, usize)>, end: usize| {
        if let Some((key, from)) = s {
            let mut refs = Vec::new();
            refs_in(&inner[from..end], &mut refs);
            out.push((key, refs));
        }
    };
    while i < inner.len() {
        let b = inner[i];
        if inner[i..].starts_with(b"<<") {
            depth += 1;
            i += 2;
        } else if inner[i..].starts_with(b">>") {
            depth -= 1;
            i += 2;
        } else if b == b'[' {
            depth += 1;
            i += 1;
        } else if b == b']' {
            depth -= 1;
            i += 1;
        } else if b == b'(' {
            // (a string: its parentheses balanced, its escapes kept)
            let mut d = 0i32;
            while i < inner.len() {
                match inner[i] {
                    b'\\' => i += 1,
                    b'(' => d += 1,
                    b')' => {
                        d -= 1;
                        if d == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            i += 1;
        } else if b == b'/' && depth == 0 {
            // (a key where a value ended: the next entry)
            let j = inner[i + 1..]
                .iter()
                .position(|&c| c.is_ascii_whitespace() || b"[]<>/()".contains(&c))
                .map_or(inner.len(), |k| i + 1 + k);
            let is_key = match &start {
                None => true,
                Some((_, from)) => !inner[*from..i].trim_ascii().is_empty(),
            };
            if is_key {
                close(&mut out, start.take(), i);
                start = Some((inner[i + 1..j].to_vec(), j));
            }
            i = j;
        } else {
            i += 1;
        }
        if depth < 0 {
            return None;
        }
    }
    if depth != 0 {
        return None;
    }
    close(&mut out, start.take(), inner.len());
    Some(out)
}

/// The objects PDF text `t` names by reference (`12 0 R`), added to `out`.
fn refs_in(t: &[u8], out: &mut Vec<i64>) {
    let w: Vec<&[u8]> = t
        .split(|c| c.is_ascii_whitespace() || b"[]<>/()".contains(c))
        .filter(|w| !w.is_empty())
        .collect();
    for x in w.windows(3) {
        if x[2] == b"R"
            && x[1].iter().all(u8::is_ascii_digit)
            && let Ok(s) = std::str::from_utf8(x[0])
            && let Ok(n) = s.parse::<i64>()
        {
            out.push(n);
        }
    }
}

/// A read-time command kept while the evaluation streams its pages
/// ([`StreamObjs`]): its serial and step, the number TeX read back for
/// its object, and what that object is.
#[derive(Clone)]
pub(crate) struct Claim {
    serial: u64,
    /// What it is made of (its input's digest): two commands claiming a
    /// number with the same make the same object.
    made_of: u64,
    rt: Option<i64>,
    cmd: Arc<Cmd>,
    /// Its object has its body once the command ran (an image, a form, an
    /// object with its text); not a reserved number, not a link's.
    body: bool,
    /// `\pdfobj useobjnum n`: the body of object `n`.
    fill: Option<i64>,
    /// The objects it draws with: the images, forms and objects a form's
    /// box names, those a form's resources or an object's text names.
    needs: Vec<i64>,
    /// Those it only names (in a form's literals, its attributes).
    names: Vec<i64>,
    /// What it makes: an image, a form, an object (its text), else (a
    /// link's number, an annotation's, a reserved number).
    kind: ClaimKind,
    /// A form's resource dictionaries of their own among `needs`: of their
    /// entries, those its content names (`uses`) are drawn with
    /// ([`resource_refs`]).
    dicts: Vec<i64>,
    /// The names a form's content shows ([`ContentNames`]): none, not
    /// known.
    uses: Option<ContentNames>,
    /// An object whose text is a dictionary: its entries and the objects
    /// each names ([`dict_entries`]), what a resource dictionary of its
    /// own gives a content that names one entry of it.
    entries: Option<Arc<DictEntries>>,
    /// The objects an object's attributes name.
    attr: Vec<i64>,
}

/// What a read-time command makes ([`Claim::kind`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClaimKind {
    Image,
    Form,
    Object,
    Other,
}

impl Claim {
    /// The claim of the command of `input` ([`command_with`]).
    pub(crate) fn of(v: &Values, input: ValueId, serial: u64, cmd: Arc<Cmd>) -> Claim {
        let xs = list_of(v, input);
        let text = |k: usize| {
            xs.get(k)
                .and_then(|&t| v.with_str(t, crate::pdfprim::bytes))
                .unwrap_or_default()
        };
        let int = |k: usize| xs.get(k).map_or(0, |&n| int_of(v, n));
        let mut c = Claim {
            serial,
            made_of: v.digest(input),
            rt: None,
            cmd,
            body: false,
            fill: None,
            needs: Vec::new(),
            names: Vec::new(),
            kind: ClaimKind::Other,
            dicts: Vec::new(),
            uses: None,
            entries: None,
            attr: Vec::new(),
        };
        match xs.first().map(|&k| str_of(v, k)).as_deref() {
            Some("ximage") => {
                c.kind = ClaimKind::Image;
                c.body = true;
                refs_in(&text(4), &mut c.names);
            }
            Some("xform") => {
                c.kind = ClaimKind::Form;
                c.body = true;
                refs_in(&text(1), &mut c.names);
                // (its content's own words: those of its box's literals,
                // specials and colours, where the box is read; the rest of
                // its content (its text, rules, images and forms) names no
                // object of its resources' text)
                let mut side = Side::default();
                let mut words: Option<Vec<u8>> = None;
                if let Some(&b) = xs.get(3)
                    && crate::nodes::decode(v, b, &mut side).is_some()
                {
                    let words = words.get_or_insert_with(Vec::new);
                    for w in side.whats {
                        let ys = list_of(v, w);
                        match ys.first().map(|&k| str_of(v, k)).as_deref() {
                            Some("pdf:refximage" | "pdf:refxform" | "pdf:refobj") => {
                                c.needs.push(ys.get(1).map_or(0, |&n| int_of(v, n)));
                            }
                            _ => {
                                for &y in &ys {
                                    if let Some(t) = v.with_str(y, crate::pdfprim::bytes) {
                                        refs_in(&t, &mut c.names);
                                        words.extend_from_slice(&t);
                                        words.push(b' ');
                                    }
                                }
                            }
                        }
                    }
                }
                // (of its resources, those its content draws with, as a
                // page's: [`resource_refs`])
                let lits = words.as_deref().unwrap_or_default();
                resource_refs(
                    &text(2),
                    lits,
                    words.is_some(),
                    &mut c.needs,
                    &mut c.names,
                    &mut c.dicts,
                );
                c.uses = words.as_deref().map(content_names);
            }
            Some("obj") => {
                c.kind = ClaimKind::Object;
                let n = int(1);
                if n > 0 {
                    c.fill = Some(n);
                } else {
                    c.body = true;
                }
                // (a `file` object's text is its file's bytes: not read)
                if int(4) == 0 {
                    let t = text(5);
                    refs_in(&t, &mut c.needs);
                    c.entries = dict_entries(&t).map(Arc::new);
                }
                refs_in(&text(3), &mut c.attr);
                c.needs.extend(&c.attr);
            }
            _ => {}
        }
        c
    }
}

/// The read-time commands of the evaluation that streams its pages
/// (`crate::run::Ops::stream_objs`), by their key (their node and place,
/// [`command_with`]: a run made again replaces its own), by the number
/// TeX read back for their objects ([`note_read_time`]), and those that
/// give a reserved object its body (`\pdfobj useobjnum`). A page drawn
/// alone ([`page_alone`]) takes the commands of the objects it names.
/// A number two commands claim is no one's: the pages that name it are
/// not exact.
#[derive(Default)]
pub(crate) struct StreamObjs {
    by_key: FxHashMap<i64, Claim>,
    by_num: FxHashMap<i64, Vec<i64>>,
    fills: FxHashMap<i64, Vec<i64>>,
    /// What the pages' files keep across files: their fonts' programs,
    /// their images' streams ([`phitex_pdf::StreamMemo`]).
    memo: Arc<phitex_pdf::StreamMemo>,
}

impl StreamObjs {
    /// What the pages' files keep across files ([`EndFields::pngs`]).
    pub(crate) fn memo(&self) -> Arc<phitex_pdf::StreamMemo> {
        self.memo.clone()
    }
}

/// A command a page drawn alone takes ([`Found::cmds`]).
type FoundCmd = (i64, u64, Option<i64>, Arc<Cmd>, u64);

/// What a page drawn alone takes ([`StreamObjs::closure`]).
struct Found {
    /// The commands, in their objects' order: key, serial, number, step,
    /// and what it is made of ([`Claim::made_of`]).
    cmds: Vec<FoundCmd>,
    /// Every object it draws with was found complete.
    complete: bool,
    /// The numbers the commands taken name.
    named: Vec<i64>,
    /// The objects drawn with that were not found complete.
    missing: Vec<i64>,
}

impl StreamObjs {
    fn unindex(&mut self, key: i64) {
        let Some(c) = self.by_key.get(&key) else {
            return;
        };
        if let Some(n) = c.rt
            && let Some(ks) = self.by_num.get_mut(&n)
        {
            ks.retain(|&k| k != key);
        }
        if let Some(n) = c.fill
            && let Some(ks) = self.fills.get_mut(&n)
        {
            ks.retain(|&k| k != key);
        }
    }

    /// The command of key `key` made (again).
    pub(crate) fn claim(&mut self, key: i64, c: Claim) {
        self.unindex(key);
        if let Some(n) = c.fill {
            self.fills.entry(n).or_default().push(key);
        }
        self.by_key.insert(key, c);
    }

    /// The command of key `key` numbered `n` by TeX.
    pub(crate) fn numbered(&mut self, key: i64, n: i64) {
        if let Some(old) = self.by_key.get(&key).and_then(|c| c.rt)
            && let Some(ks) = self.by_num.get_mut(&old)
        {
            ks.retain(|&k| k != key);
        }
        if let Some(c) = self.by_key.get_mut(&key) {
            c.rt = Some(n);
            self.by_num.entry(n).or_default().push(key);
        }
    }

    /// How many commands are kept.
    pub(crate) fn len(&self) -> usize {
        self.by_key.len()
    }

    /// The one object the commands `ks` make: one command, or several
    /// made of the same input (a run's commands made again by another
    /// node, a cut moved; the stale one's claim stands beside it) — the
    /// latest of them.
    fn one(&self, ks: Option<&Vec<i64>>) -> Option<(i64, &Claim)> {
        let ks = ks?;
        let &k = ks.last()?;
        let c = self.by_key.get(&k)?;
        ks.iter()
            .all(|j| {
                self.by_key
                    .get(j)
                    .is_some_and(|o| o.made_of == c.made_of && o.fill == c.fill)
            })
            .then_some((k, c))
    }

    /// The commands of the objects `need` names, followed through what
    /// theirs need in turn, and those of the link numbers `rels`. Of
    /// those, a resource dictionary of its own (`dicts`, a page's; a
    /// form's, [`Claim::dicts`]) is followed only through its entries the
    /// content drawing with it names (`names`; a form's [`Claim::uses`]):
    /// pgf's graphics states' dictionary names every soft mask of the
    /// document, a page drawing with one takes that one's form.
    #[allow(clippy::too_many_lines)]
    fn closure(&self, need: &[i64], dicts: &[i64], names: &ContentNames, rels: &[i64]) -> Found {
        let mut out = Found {
            cmds: Vec::new(),
            complete: true,
            named: Vec::new(),
            missing: Vec::new(),
        };
        let mut taken: FxHashSet<i64> = FxHashSet::default();
        let mut order: Vec<((i64, u8), i64)> = Vec::new();
        // (an object to follow, through the entries its drawer names,
        // or whole)
        let mut todo: Vec<(i64, Option<ContentNames>)> = need
            .iter()
            .map(|&n| (n, dicts.contains(&n).then(|| names.clone())))
            .collect();
        // (each object followed: whole, or through the entries named so
        // far; found complete or not, once)
        let mut followed: FxHashMap<i64, Option<FxHashSet<Vec<u8>>>> = FxHashMap::default();
        while let Some((n, by)) = todo.pop() {
            let first = !followed.contains_key(&n);
            // (the entries to follow now: none new, nothing to do)
            let new_keys: Option<Vec<Vec<u8>>> = match (followed.get(&n), &by) {
                (Some(None), _) => continue,
                (_, None) => None,
                (Some(Some(done)), Some(by)) => {
                    let k: Vec<Vec<u8>> =
                        by.iter().filter(|k| !done.contains(*k)).cloned().collect();
                    if k.is_empty() {
                        continue;
                    }
                    Some(k)
                }
                (None, Some(by)) => Some(by.iter().cloned().collect()),
            };
            match &new_keys {
                None => {
                    followed.insert(n, None);
                }
                Some(k) => {
                    if let Some(done) = followed
                        .entry(n)
                        .or_insert_with(|| Some(FxHashSet::default()))
                    {
                        done.extend(k.iter().cloned());
                    }
                }
            }
            let Some((k, c)) = self.one(self.by_num.get(&n)) else {
                if first {
                    if crate::exec::obs_flag!("PHITEX_STREAM_TRACE") {
                        eprintln!(
                            "stream: object {n}: {} commands claim it",
                            self.by_num.get(&n).map_or(0, Vec::len)
                        );
                    }
                    out.complete = false;
                    out.missing.push(n);
                }
                continue;
            };
            let mut take = vec![(k, c, 0u8)];
            if !c.body {
                if let Some((fk, f)) = self.one(self.fills.get(&n)) {
                    take.push((fk, f, 1));
                } else if first {
                    out.complete = false;
                    out.missing.push(n);
                }
            }
            for (k, c, at) in take {
                if taken.insert(k) {
                    order.push(((n, at), k));
                    // (every object its text names numbered past, drawn
                    // with or not: its own objects not given their numbers)
                    out.named.extend(&c.needs);
                    out.named.extend(&c.names);
                }
                // (a dictionary followed through the entries named)
                if let (Some(keys), Some(es)) = (&new_keys, &c.entries) {
                    for (key, refs) in es.iter() {
                        if keys.contains(key) {
                            todo.extend(refs.iter().map(|&r| (r, None)));
                        }
                    }
                    todo.extend(c.attr.iter().map(|&r| (r, None)));
                } else {
                    let uses = c.uses.clone();
                    todo.extend(c.needs.iter().map(|&r| {
                        let by = uses.as_ref().filter(|_| c.dicts.contains(&r)).cloned();
                        (r, by)
                    }));
                }
            }
        }
        // (a link's or an annotation's number: its command, which the
        // link numbers it by, after the objects)
        for &t in rels {
            if let Some((k, _)) = self.one(self.by_num.get(&t))
                && taken.insert(k)
            {
                order.push(((i64::MAX, 0), k));
            }
        }
        order.sort_unstable();
        for (_, k) in order {
            if let Some(c) = self.by_key.get(&k) {
                out.cmds.push((
                    k,
                    c.serial,
                    c.rt.filter(|_| c.fill.is_none()),
                    c.cmd.clone(),
                    c.made_of,
                ));
            }
        }
        out
    }
}

/// The items of the pieces page `pc`'s sealed lines are in
/// ([`crate::pages::PITEMS`], read through paths: the units' pieces,
/// then those pieces' items whole), by piece.
fn sealed_units(
    cx: &mut phitex_defuse::Ctx<'_>,
    pc: &PagePiece,
) -> Result<FxHashMap<i64, ValueId>, phitex_defuse::Stop> {
    use phitex_defuse::Step;
    let v = cx.values();
    let mut out = FxHashMap::default();
    // (the units of its own lines only, in the finisher's window, each
    // at its place: its piece checked; a finisher with no window, its
    // page's sealed lines all from other finishers' pieces: by piece
    // below)
    let want = &pc.pieces;
    if want.is_empty() {
        return Ok(out);
    }
    let node = crate::pages::node_of;
    let (w, at) = match &pc.places {
        Some((after, to, at)) => (
            Some(cx.view_through(v.field(crate::pages::PITEMS), after.map(node), node(*to))?),
            &at[..],
        ),
        None => (None, &[][..]),
    };
    for &(p, i) in at.iter().filter(|x| want.binary_search(&x.0).is_ok()) {
        let Some(w) = w else { break };
        let Some(u) = cx.at(w, Step::Index(i)) else {
            continue;
        };
        if cx.get(u, Step::Index(0)).and_then(|x| v.as_int(x)) != Some(p) {
            continue;
        }
        if let Some(x) = cx.at(u, Step::Index(2)).map(|x| cx.whole(x)) {
            out.insert(p, x);
        }
    }
    // (a line a routine gave back from a piece outside the window: its
    // piece's unit, read by itself)
    for &p in want {
        if !out.contains_key(&p)
            && let Some(x) = crate::pages::unit_items_of(cx, p)?
        {
            out.insert(p, x);
        }
    }
    Ok(out)
}

/// Sealed line `s`'s box as its piece made it, from `units` (its
/// piece's items, by piece).
fn line_of(
    v: &Values,
    units: &FxHashMap<i64, ValueId>,
    s: &crate::nodes::Sealed,
) -> Option<ValueId> {
    let items = *units.get(&s.piece)?;
    let item = v
        .with_list(items, |xs| xs.get(s.k as usize).copied())
        .flatten()?;
    v.with_list(item, |ys| ys.get(1).copied()).flatten()
}

/// Each shipped page's allocations as pdfTeX makes them at `\\shipout`
/// (pdfTeX §752–§768), contributed by the page's write side (its
/// finisher, every round) where it ships: `[fixed, [font names],
/// [destination names], [shipout fonts], compressible, read-time count,
/// [read-time fonts], [read-time destinations], read-time object stream
/// writes, [mark events], node, [read-time pages], break, [forms],
/// [read-time forms]`: the objects the page
/// always takes (its object unless a `\\pdfpageref` or an action made it
/// first, by its place in the line, its contents, its resources),
/// the fonts it uses by name (an object for each name first used), the
/// destinations it defines (an object for each first named; each first
/// defined written into an object stream), the fonts the shipout itself
/// loads (a virtual font's local fonts, `pdftexspace`: pdfTeX's font
/// numbers after them), and the objects it writes into object streams
/// besides its destinations (its dictionary, its resources, its
/// annotations; a stream's own object every 100, `\\pdfobjcompresslevel`
/// above 0), and the forms it names that nothing wrote before (pdfTeX
/// writes each after the page, an object for its resources each, into an
/// object stream where they compress: [`forms_named`]). A read-time
/// command's object number is TeX's count of the read-time allocations before it plus the fold of this over the line
/// before it ([`page_offset`]): an in-round value, no loop-back.
///
/// The read-time count before the page is in the entry only where the
/// run that ships it has read it already (its own read-time commands
/// before the `\\shipout`); otherwise it is -1, and the one reader that
/// needs it (`\\pdfpageref` of a shipped page, [`shipped_page_obj`])
/// reads it before the shipping node: a finisher does not read the
/// count, so an edit that changes it does not run the finishers after
/// it again.
pub(crate) const ALLOCS: &str = "pdf:alloc";

/// The fonts a shipout loads by name and size (a virtual font's local
/// fonts, those made anew apart; an expandable virtual font's local
/// fonts' expanded ones), for [`ALLOCS`].
fn shipout_fonts(v: &Values, fonts: &Fonts) -> Vec<ValueId> {
    let mut out: Vec<ValueId> = fonts
        .locals
        .iter()
        .map(|(n, sz, fresh)| match fresh {
            Some((k, path)) => {
                let path: Vec<String> = path.iter().map(ToString::to_string).collect();
                v.str(&format!("{n}@{sz}#{k}.{}", path.join(".")))
            }
            None => v.str(&format!("{n}@{sz}")),
        })
        .collect();
    for (f, &(st, sh)) in &fonts.vf_exp {
        for &(_, g) in fonts
            .vfs
            .get(f)
            .map(|x| x.fonts.as_slice())
            .unwrap_or_default()
        {
            if let Some((n, sz)) = fonts.name_size(g) {
                for e in [st, -sh] {
                    if e != 0 {
                        out.push(v.str(&format!("{}@{sz}", crate::fonts::expanded_name(&n, e))));
                    }
                }
            }
        }
    }
    out
}

/// The real fonts the characters of virtual fonts in `list` are
/// written in (`do_vf_packet`, as [`crate::vfreach`] reaches them),
/// into `out`: the list as shipping walks it (a discretionary's
/// replacement, leaders' box).
fn vf_written(list: &[Node], fonts: &Fonts, out: &mut BTreeSet<FontId>) {
    for n in list {
        match n {
            Node::Char { font, ch } if fonts.vfs.contains_key(font) => {
                vf_char_written(*font, *ch, fonts, 0, out);
            }
            Node::Lig(l) if fonts.vfs.contains_key(&l.font) => {
                vf_char_written(l.font, l.ch, fonts, 0, out);
            }
            Node::Box(b) => vf_written(&b.list, fonts, out),
            Node::Disc(d) => vf_written(&d.replace, fonts, out),
            Node::Glue(g) => {
                if let Some(l) = &g.leader {
                    vf_written(std::slice::from_ref(&**l), fonts, out);
                }
            }
            _ => {}
        }
    }
}

/// Whether font `g` has character `c` (`do_char`'s check).
fn has_char(fonts: &Fonts, g: FontId, c: u16) -> bool {
    fonts.by_id.contains_key(&g)
        && u8::try_from(c)
            .is_ok_and(|c| phitex_pdf::FontSource::metrics(fonts, g).char(c).is_some())
}

/// [`vf_written`] of character `c` of virtual font `f`, `depth` packets
/// in.
fn vf_char_written(f: FontId, c: u16, fonts: &Fonts, depth: usize, out: &mut BTreeSet<FontId>) {
    let Some(vf) = fonts.vfs.get(&f) else {
        return;
    };
    if depth >= crate::vfreach::VF_MAX_RECURSION {
        return;
    }
    let Some(p) = u8::try_from(c).ok().and_then(|c| vf.packets.get(&c)) else {
        return;
    };
    let nums: Vec<u32> = vf.fonts.iter().map(|x| x.0).collect();
    for (k, ch) in crate::vfreach::packet_chars(p, &nums) {
        let Some(&(_, g)) = vf.fonts.iter().find(|x| x.0 == k) else {
            continue;
        };
        if !has_char(fonts, g, ch) {
            continue;
        }
        if fonts.vfs.contains_key(&g) {
            vf_char_written(g, ch, fonts, depth + 1, out);
        } else {
            out.insert(g);
        }
    }
}

/// The font path `p` names in `fonts` ([`crate::vfreach`]: a font, then
/// the local font numbers of the packets on the way), a real one.
fn resolve_path(fonts: &Fonts, p: &[u32]) -> Option<FontId> {
    let (&f, rest) = p.split_first()?;
    let mut g = FontId::from(f);
    for &k in rest {
        g = fonts.vfs.get(&g)?.fonts.iter().find(|x| x.0 == k)?.1;
    }
    (fonts.by_id.contains_key(&g) && !fonts.vfs.contains_key(&g)).then_some(g)
}

/// The page's allocations ([`ALLOCS`]), from the write side: its box's
/// fonts (`fonts`, the writer's view), its whatsits and the parameters
/// in force.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(crate) fn page_allocs(
    r: &mut Run<'_, '_>,
    ids: &[u32],
    bx: &BoxNode,
    lazy: &[ValueId],
    fonts: &Fonts,
    side_whats: &[ValueId],
    marks: ValueId,
) -> R<()> {
    let v = r.v;
    // (its object unless a reference or a link's action made it first:
    // the fold knows the page's number, [`RT_PAGE`])
    let fixed = 3;
    // (the real fonts its characters are written in, an object each
    // where none of its name was made before: its fonts that are not
    // virtual, and the real fonts its virtual fonts' characters reach
    // through their packets, [`crate::vfreach`]: in its lines that are
    // not sealed by walking them, in its sealed lines by their
    // stand-ins' paths)
    let mut real: BTreeSet<FontId> = BTreeSet::new();
    let mut any_vf = false;
    for &f in ids {
        let id = FontId::from(f);
        if fonts.vfs.contains_key(&id) {
            any_vf = true;
        } else if fonts.by_id.contains_key(&id) {
            real.insert(id);
        }
    }
    if any_vf {
        vf_written(&bx.list, fonts, &mut real);
        for s in lazy.iter().filter_map(|&l| crate::nodes::sealed_of(v, l)) {
            for p in crate::vfreach::paths_of_value(v, s.reached) {
                if let Some(g) = resolve_path(fonts, &p) {
                    real.insert(g);
                }
            }
        }
    }
    // (an auto-expanded font's object is its base's, `pdf_init_font`'s
    // second case: the base's name, `pdf_font_blink`)
    let mut names: Vec<ValueId> = real
        .into_iter()
        .map(|id| {
            let id = fonts
                .exp
                .get(&id)
                .filter(|x| x.auto && fonts.by_id.contains_key(&x.base))
                .map_or(id, |x| x.base);
            v.str(&object_key(fonts, id))
        })
        .collect();
    let mut dests: Vec<ValueId> = Vec::new();
    let mut annots = 0i64;
    // (the images the page shows: each written after the page by the
    // first page that shows it, unless `\immediate` wrote it, with what
    // writing it makes, [`crate::pdfprim`]'s `ximage_own_info`)
    let mut images: Vec<ValueId> = Vec::new();
    let mut group_wanted = false;
    // (the raw objects the page names, `\pdfrefobj`, that are neither
    // streams nor written by `\immediate`: pdfTeX writes each after the
    // page's dictionary where a page first names it ("Write out pending
    // raw objects", `pdf_write_obj`'s `pdf_begin_obj(k, 1)`), into an
    // object stream where they compress)
    let mut raw: Vec<ValueId> = Vec::new();
    for &w in side_whats {
        let xs = list_of(v, w);
        match xs.first().map(|&k| str_of(v, k)).as_deref() {
            Some("pdf:refobj") => {
                let n = xs.get(1).and_then(|&x| v.as_int(x)).unwrap_or(0);
                let kind = r
                    .get(&format!("pdf:objbody:{n}"))?
                    .and_then(|x| v.as_int(x));
                if kind.is_some_and(|k| k & 6 == 0) {
                    raw.push(v.int(n));
                }
            }
            Some("pdf:dest") => {
                if let Some(&id) = xs.get(1) {
                    dests.push(id);
                }
            }
            Some("pdf:annot" | "pdf:startlink") => annots += 1,
            Some("pdf:refximage") => {
                let n = xs.get(1).and_then(|&x| v.as_int(x)).unwrap_or(0);
                if let Some(x) = r.get(&format!("pdf:ximage:{n}"))? {
                    let at = |k: usize| crate::val::int_at(v, x, k);
                    if at(12) == 0 {
                        group_wanted |= at(13) != 0;
                        images.push(v.list(vec![
                            v.int(n),
                            v.int(at(10)),
                            v.int(at(11)),
                            v.int(at(13)),
                        ]));
                    }
                }
            }
            _ => {}
        }
    }
    let mut ship_fonts = shipout_fonts(v, fonts);
    if fonts.space.is_some() {
        ship_fonts.push(v.str("pdftexspace@0"));
        // (and its font object, made where the page first uses it as
        // any font's, `pdf_use_font`: the fold counted the fonts the
        // list names only, so a page of `\pdfinterwordspaceon` spaces
        // was an object short, tex-vpat's struct elements one number
        // low from its first page on)
        names.push(v.str("pdftexspace@0"));
    }
    // (the page's dictionary and resources, and each annotation it
    // writes, go into an object stream where they compress; its
    // destinations too, counted by the fold where first defined)
    let compressible = if r.param("pdfobjcompresslevel")? > 0 {
        2 + annots
    } else {
        0
    };
    // (the read-time objects made before the page: its own object's
    // number, after its resources', counts them; counted here only
    // where this run made or read one before the shipout, else by the
    // reader that needs it, before this node)
    let read_time = if r.rt_made > 0 || r.st.is_loaded(crate::fields::cell::PDF_OBJNUM) {
        let me = r.cx.node().raw();
        crate::pdfprim::rt_before(r, me)? + r.rt_made
    } else {
        -1
    };
    // (what read-time commands named first is in the allocations
    // themselves, where they named it, [`rt_named`]: the page reads none
    // of it)
    let rt_fonts = v.list(Vec::new());
    let rt_dests = v.list(Vec::new());
    // (the read-time writes into object streams before it: entries of
    // the allocations, [`os_write`])
    let rt_os = v.int(0);
    let rt_pages = v.list(Vec::new());
    // (the forms the page names, written with it where nothing wrote
    // them before, and those read-time writes wrote: [`forms_named`])
    let forms: Vec<ValueId> = forms_named(r, side_whats)?
        .into_iter()
        .map(|n| v.int(n))
        .collect();
    let rt_forms = v.list(Vec::new());
    // (an image here that needs the document's transparency group: has a
    // read-time write written it?)
    let rt_group = group_wanted && r.get(RT_PNG_GROUP)?.is_some();
    // (where the page broke, for a page firing inside a piece: the
    // piece and its candidate, [`page_offset_at`])
    let brk = r
        .fin
        .as_ref()
        .and_then(|c| c.brk)
        .filter(|b| b.2)
        .map_or(ValueId::UNIT, |(pid, k, _)| {
            v.list(vec![v.int(pid), v.int(k)])
        });
    let e = v.list(vec![
        v.int(fixed),
        v.list(names),
        v.list(dests),
        v.list(ship_fonts),
        v.int(compressible),
        v.int(read_time),
        rt_fonts,
        rt_dests,
        rt_os,
        marks,
        v.int(i64::from_ne_bytes(r.cx.node().raw().to_ne_bytes())),
        rt_pages,
        brk,
        v.list(forms),
        rt_forms,
        v.list(images),
        v.list(raw),
        v.int(i64::from(rt_group)),
    ]);
    if crate::exec::obs_flag!("PHITEX_ALLOC_TRACE") {
        eprintln!("alloc: page (node {}): {}", r.cx.node().raw(), v.render(e));
    }
    r.contribute(ALLOCS, v.seq_unit(e));
    Ok(())
}

/// The events of a page's shipout that make objects past its fixed
/// ones, in the order the walk meets them (pdfTeX §729, §738, §1612ff):
/// `[0, level, n]` n hboxes entered at `level` since the mark before
/// (the state the same for all of them; a link running at that
/// level continues in each, `append_link`: an object a piece);
/// `[1, level, kind, target]` a link started (`do_link`; its action's
/// target, got when each piece is written: `kind` 1 a destination, 2 a
/// thread, 3 a page by number, 0 none); `[2]` a link ended; `[3, on]`
/// running links on or off; `[4, level, n]` n vboxes entered at `level`
/// (a thread continues in each, `append_thread`); `[5, start, level,
/// running, id]` a thread's bead (`do_thread`: the bead and its
/// rectangle's object, the thread's own where first named); `[6]` a
/// thread ended (a sealed line's whatsits where its skeleton has them,
/// `crate::nodes::sealed_skeleton`). The state they act on (the link
/// stack, the thread) runs on over the pages, so the fold of the line
/// ([`fold_allocs`]) counts them.
#[allow(clippy::too_many_lines)]
fn mark_events(
    v: &Values,
    bx: &BoxNode,
    resolved: &FxHashMap<u32, ValueId>,
    side: &Side,
) -> ValueId {
    struct Walk<'a> {
        v: &'a Values,
        resolved: &'a FxHashMap<u32, ValueId>,
        side: &'a Side,
        cur_s: i64,
        seg: BTreeMap<(i64, i64), i64>,
        ev: Vec<Vec<ValueId>>,
    }
    impl Walk<'_> {
        fn count(&mut self, code: i64, level: i64) {
            *self.seg.entry((code, level)).or_insert(0) += 1;
        }
        /// The boxes entered since the last mark (the state is the
        /// same for all of them), before the next.
        fn flush(&mut self) {
            let v = self.v;
            for ((code, level), n) in std::mem::take(&mut self.seg) {
                self.ev.push(vec![v.int(code), v.int(level), v.int(n)]);
            }
        }
        fn push(&mut self, e: Vec<ValueId>) {
            self.flush();
            self.ev.push(e);
        }
        fn what(&mut self, h: u32, vertical: bool) {
            let v = self.v;
            let Some(&d) = self.resolved.get(&h) else {
                return;
            };
            let ys = list_of(v, d);
            let kind = ys.first().map(|&k| str_of(v, k)).unwrap_or_default();
            let int = |k: usize| ys.get(k).map_or(0, |&n| int_of(v, n));
            match kind.as_str() {
                "pdf:startlink" if !vertical => {
                    let a = ys.get(6).map(|&a| list_of(v, a)).unwrap_or_default();
                    let ak = a.first().map(|&k| str_of(v, k)).unwrap_or_default();
                    let local = a.get(1).is_none_or(|&f| str_of(v, f).is_empty());
                    let page = a.get(2).copied().filter(|&p| p != ValueId::UNIT);
                    let id = a.get(3).copied().unwrap_or(ValueId::UNIT);
                    let named = !list_of(v, id).is_empty();
                    let (target, what) = match (ak.as_str(), page) {
                        ("goto", Some(p)) if local => {
                            (3, v.int(list_of(v, p).first().map_or(0, |&n| int_of(v, n))))
                        }
                        ("goto", None) if local && named => (1, id),
                        ("thread", _) if local && named => (2, id),
                        _ => (0, ValueId::UNIT),
                    };
                    // (a local `goto`'s structure destination, `/SD`)
                    let sid = a
                        .get(5)
                        .copied()
                        .filter(|&x| local && ak == "goto" && x != ValueId::UNIT)
                        .unwrap_or(ValueId::UNIT);
                    self.push(vec![v.int(1), v.int(self.cur_s), v.int(target), what, sid]);
                }
                "pdf:endlink" if !vertical => self.push(vec![v.int(2)]),
                "rloff" => self.push(vec![v.int(3), v.int(0)]),
                "rlon" => self.push(vec![v.int(3), v.int(1)]),
                "pdf:thread" | "pdf:startthread" => {
                    let start = kind == "pdf:startthread";
                    if start && !vertical {
                        return;
                    }
                    let running = i32::try_from(int(4)).ok() == Some(phitex_typeset::node::RUNNING);
                    self.push(vec![
                        v.int(5),
                        v.int(i64::from(start)),
                        v.int(self.cur_s),
                        v.int(i64::from(running)),
                        ys.get(1).copied().unwrap_or(ValueId::UNIT),
                    ]);
                }
                "pdf:endthread" if vertical => self.push(vec![v.int(6)]),
                _ => {}
            }
        }
        /// `skel`: `list` is a sealed line's skeleton, its boxes all entered
        /// (their lists there only what they hold of whatsits).
        fn nodes(&mut self, list: &[phitex_typeset::node::Node], vertical: bool, skel: bool) {
            use phitex_typeset::node::Node;
            for p in list {
                match p {
                    // (§733, §742: a box with an empty list is not entered)
                    Node::Box(b) if skel || !b.list.is_empty() => self.boxed(b, skel),
                    Node::Whatsit(h, _) => self.what(*h, vertical),
                    Node::Disc(d) if !vertical => self.nodes(&d.replace, false, skel),
                    _ => {}
                }
            }
        }
        fn boxed(&mut self, b: &BoxNode, skel: bool) {
            use phitex_typeset::node::BoxKind;
            self.cur_s += 1;
            let vertical = b.kind == BoxKind::V;
            self.count(if vertical { 4 } else { 0 }, self.cur_s);
            match crate::nodes::sealed_skeleton(b, self.side) {
                Some(list) => self.nodes(list, vertical, true),
                None => self.nodes(&b.list, vertical, skel),
            }
            self.cur_s -= 1;
        }
    }
    let mut w = Walk {
        v,
        resolved,
        side,
        cur_s: -1,
        seg: BTreeMap::new(),
        ev: Vec::new(),
    };
    w.boxed(bx, false);
    w.flush();
    v.list(w.ev.into_iter().map(|e| v.list(e)).collect())
}

/// What the read-time fold knows a real font's object by
/// (`pdf_init_font`): a scalable font's TFM name, which every font of
/// that name shares (loaded at another size), and the font itself where
/// it is not scalable (a PK font, an object at each size: pdfTeX never
/// shares one).
pub(crate) fn object_key(fonts: &Fonts, id: FontId) -> String {
    let name = String::from_utf8_lossy(phitex_pdf::FontSource::name(fonts, id)).into_owned();
    let scalable = phitex_pdf::FontSource::map_entry(fonts, id).is_some_and(|m| !m.is_pk());
    if scalable || fonts.vfs.contains_key(&id) {
        name
    } else {
        format!("{name}\u{0}{id}")
    }
}

/// Font `f`'s [`object_key`] as a read-time command sees it.
pub(crate) fn read_object_key(r: &mut Run<'_, '_>, f: i64) -> R<String> {
    let id = u32::try_from(f).unwrap_or(0);
    let fs = fonts_recorded(r, &[id], false, false)?;
    Ok(object_key(&fs, id))
}

/// The fonts a read-time write uses (an `\\immediate\\pdfxform`'s):
/// an object made for each name no page shipped before and no read-time
/// write before used (`pdf:rtfonts`, which the pages' allocations carry,
/// [`ALLOCS`]).
pub(crate) fn fonts_first_used(r: &mut Run<'_, '_>, names: &[String]) {
    let v = r.v;
    // (named, not counted: whether a page made the font's object first
    // is the pages' fold's to say, where a read needs the count,
    // [`page_offset`]; the write itself only reaches PDF bytes)
    for n in names {
        rt_named(r, RT_FONT, v.str(n));
    }
}

/// The allocations before this node ([`ALLOCS`]); `PHITEX_ALLOCS_TRACE`
/// (observe): which node read them.
fn allocs_range(r: &mut Run<'_, '_>, why: &str) -> R<ValueId> {
    // (what a page firing at a candidate this piece ran through made
    // comes first: `Run::order_after_pages`)
    r.order_after_pages(why)?;
    if crate::exec::obs_flag!("PHITEX_ALLOCS_TRACE") {
        eprintln!("allocs-read: node {} {why}", r.cx.node().raw());
    }
    let v = r.v;
    Ok(r.cx.fold(v.field(ALLOCS), None, None)?)
}

/// The projection of the allocations' fold a read of a count goes
/// through ([`alloc_count`]): `[objects, fonts]`, the objects the pages
/// made and the fonts their shipouts loaded.
pub(crate) fn allocs_projection(x: ValueId, v: &Values) -> ValueId {
    let f = fold_allocs(v, x);
    v.list(vec![v.int(f.objects), v.int(f.ship_fonts)])
}
const ALLOC_OBJECTS: u32 = 0;
const ALLOC_FONTS: u32 = 1;

/// Count `k` of the allocations before this node ([`allocs_projection`]):
/// the read is of the count, which stands where they move and it does not.
fn alloc_count(r: &mut Run<'_, '_>, why: &str, k: u32) -> R<i64> {
    r.order_after_pages(why)?;
    if crate::exec::obs_flag!("PHITEX_ALLOCS_TRACE") {
        eprintln!("allocs-read: node {} {why}, count {k}", r.cx.node().raw());
    }
    let v = r.v;
    let p = r.cx.path(&[
        phitex_defuse::Step::Proj(r.ops.allocs_proj),
        phitex_defuse::Step::Index(k),
    ]);
    let n = r.cx.fold_path(v.field(ALLOCS), None, None, p)?;
    Ok(n.map_or(0, |n| int_of(v, n)))
}

/// An entry of [`ALLOCS`] a read-time command makes where it names a
/// font, a destination, a form or a page first ([`rt_named`]): `[tag,
/// kind, name]`.
const RT_TAG: &str = "rt";
const RT_FONT: i64 = 0;
const RT_DEST: i64 = 1;
const RT_FORM: i64 = 2;
const RT_PAGE: i64 = 3;
/// A read-time write into an object stream ([`os_write`]).
const RT_OS: i64 = 4;

/// A read-time command named `x` (kind [`RT_FONT`] …): an entry of
/// [`ALLOCS`] where it stands, which the pages' fold counts where none
/// was made before ([`fold_allocs`]). Not a read: the pages after it
/// read nothing of it, only the fold of the allocations sees it in its
/// place.
fn rt_named(r: &mut Run<'_, '_>, kind: i64, x: ValueId) {
    let v = r.v;
    let e = v.list(vec![v.str(RT_TAG), v.int(kind), x]);
    r.contribute(ALLOCS, v.seq_unit(e));
}

/// How many entries of kind `kind` this run made ([`rt_named`]).
fn rt_count(r: &Run<'_, '_>, kind: i64) -> i64 {
    let v = r.v;
    let f = v.field(ALLOCS);
    let mut n = 0;
    for (g, x) in &r.contribs {
        if *g != f {
            continue;
        }
        for e in v.seq_to_vec(*x) {
            if let [tag, k, _] = list_of(v, e)[..]
                && v.with_str(tag, |s| s == RT_TAG) == Some(true)
                && int_of(v, k) == kind
            {
                n += 1;
            }
        }
    }
    n
}

/// The names of kind `kind` this run's read-time commands named so far
/// ([`rt_named`]): not in the range before it.
fn rt_mine(r: &Run<'_, '_>, kind: i64) -> Vec<ValueId> {
    let v = r.v;
    let f = v.field(ALLOCS);
    let mut out = Vec::new();
    for (g, x) in &r.contribs {
        if *g != f {
            continue;
        }
        for e in v.seq_to_vec(*x) {
            if let [tag, k, n] = list_of(v, e)[..]
                && v.with_str(tag, |s| s == RT_TAG) == Some(true)
                && int_of(v, k) == kind
                && !out.contains(&n)
            {
                out.push(n);
            }
        }
    }
    out
}

/// Whether a read-time write wrote the document's transparency group
/// ([`png_group_write`]).
const RT_PNG_GROUP: &str = "pdf:rtpnggroup";

/// The forms whatsits `whats` name (`\\pdfrefxform`), with the forms
/// their boxes name in turn: pdfTeX writes each that is not written yet
/// when it ships the page or form they are in (§752's "Write out pending
/// forms", a form's own shipout writing those it names), an object for
/// its resources each.
pub(crate) fn forms_named(r: &mut Run<'_, '_>, whats: &[ValueId]) -> R<Vec<i64>> {
    let v = r.v;
    let mut out: Vec<i64> = Vec::new();
    let mut todo: Vec<ValueId> = whats.to_vec();
    while let Some(w) = todo.pop() {
        let xs = list_of(v, w);
        if xs.first().map(|&k| str_of(v, k)).as_deref() != Some("pdf:refxform") {
            continue;
        }
        let n = xs.get(1).map_or(0, |&x| int_of(v, x));
        if out.contains(&n) {
            continue;
        }
        out.push(n);
        let Some(x) = r.get(&format!("pdf:xform:{n}"))? else {
            continue;
        };
        if let Some(&b) = list_of(v, x).first() {
            let mut side = Side::default();
            if crate::nodes::decode(v, b, &mut side).is_some() {
                todo.extend(side.whats);
            }
        }
    }
    out.sort_unstable();
    Ok(out)
}

/// The bytes of the images `whats` show, directly or in the forms they
/// name, hashed together in the order met (0: none): what a page's
/// content stream does not hold of the pictures it draws.
fn images_shown(r: &mut Run<'_, '_>, whats: &[ValueId]) -> R<u64> {
    let v = r.v;
    let mut out = 0u64;
    let mut seen: Vec<(bool, i64)> = Vec::new();
    let mut todo: Vec<ValueId> = whats.to_vec();
    while let Some(w) = todo.pop() {
        let xs = list_of(v, w);
        let kind = xs.first().map(|&k| str_of(v, k));
        let form = match kind.as_deref() {
            Some("pdf:refximage") => false,
            Some("pdf:refxform") => true,
            _ => continue,
        };
        let n = xs.get(1).map_or(0, |&x| int_of(v, x));
        if seen.contains(&(form, n)) {
            continue;
        }
        seen.push((form, n));
        if form {
            let Some(x) = r.get(&format!("pdf:xform:{n}"))? else {
                continue;
            };
            if let Some(&b) = list_of(v, x).first() {
                let mut side = Side::default();
                if crate::nodes::decode(v, b, &mut side).is_some() {
                    todo.extend(side.whats);
                }
            }
        } else if let Some(x) = r.get(&format!("pdf:ximage:{n}"))? {
            let bytes = crate::val::int_at(v, x, 14).cast_unsigned();
            out = phitex_defuse::hash_words(out.max(1), &[bytes]);
        }
    }
    Ok(out)
}

/// Of forms `forms`, those no page before this run and no read-time
/// write before wrote: an `\\immediate\\pdfxform` writes them (and
/// itself), each a read-time object for its resources; all of them noted
/// written ([`rt_named`]), so a page after does not count them.
pub(crate) fn forms_first_written(r: &mut Run<'_, '_>, forms: &[i64]) -> R<Vec<i64>> {
    if forms.is_empty() {
        return Ok(Vec::new());
    }
    let v = r.v;
    let range = allocs_range(r, "forms_first_written")?;
    let f = fold_allocs(v, range);
    let mine = rt_mine(r, RT_FORM);
    let mut new = Vec::new();
    for &n in forms {
        let x = v.int(n);
        if !f.forms.contains(&x) && !new.contains(&n) && !mine.contains(&x) {
            new.push(n);
            rt_named(r, RT_FORM, x);
        }
    }
    Ok(new)
}

/// Page `n`'s object made by a read-time command before the page
/// shipped: the page then makes no object of its own ([`ALLOCS`]).
pub(crate) fn page_made_at_read_time(r: &mut Run<'_, '_>, n: i64) {
    let v = r.v;
    rt_named(r, RT_PAGE, v.int(n));
}

/// A destination a read-time command names (an outline's `goto`):
/// its object made where no page shipped before and no read-time command
/// before made it (`pdf_get_obj`).
pub(crate) fn dest_first_named(r: &mut Run<'_, '_>, id: ValueId) {
    // (named, not counted, as [`fonts_first_used`])
    rt_named(r, RT_DEST, id);
}

/// An object a read-time command writes now: with
/// `\\pdfobjcompresslevel` above 0 it goes into an object stream, whose
/// own object is made as its first object goes in (every 100: pdfTeX's
/// `pdf_os_max_objs`), counting the pages' before it.
pub(crate) fn os_write(r: &mut Run<'_, '_>) -> R<()> {
    if r.param("pdfobjcompresslevel")? <= 0 {
        return Ok(());
    }
    let v = r.v;
    let range = allocs_range(r, "os_write")?;
    let f = fold_allocs(v, range);
    // (the writes before it, the pages' and the read-time ones, its own
    // run's among them: entries of the allocations, [`rt_named`])
    let mine = rt_count(r, RT_OS);
    if (f.os_written + f.rt_os + mine) % 100 == 0 {
        bump_cell(r)?;
    }
    rt_named(r, RT_OS, ValueId::UNIT);
    Ok(())
}

/// An `\\immediate\\pdfximage` that needs the document's transparency
/// group: written with it, into an object stream, unless a page or a
/// read-time write before wrote it.
pub(crate) fn png_group_write(r: &mut Run<'_, '_>) -> R<()> {
    let v = r.v;
    let range = allocs_range(r, "png_group_write")?;
    if fold_allocs(v, range).png_group || r.get(RT_PNG_GROUP)?.is_some() {
        return Ok(());
    }
    r.set(RT_PNG_GROUP, v.int(1), true);
    os_write(r)
}

/// A read-time object counted in the `pdf:objnum` cell, made by this
/// run ([`crate::pdfprim::rt_before`]).
pub(crate) fn bump_cell(r: &mut Run<'_, '_>) -> R<()> {
    let k = r.cint(crate::fields::cell::PDF_OBJNUM)? + 1;
    let x = r.v.int(k);
    r.set_cell(crate::fields::cell::PDF_OBJNUM, x, true);
    r.rt_cells += 1;
    r.rt_made += 1;
    Ok(())
}

/// Page `n`'s object (`\\pdfpageref n`) where that page shipped before
/// this run and no reference made its object first: pdfTeX makes its
/// resources' object, then the page's (pdfTeX §752). The read-time
/// objects before it are the count the shipping run had where it
/// shipped: in the page's entry when that run read it, else the count
/// reaching the shipping node ([`ALLOCS`]).
pub(crate) fn shipped_page_obj(r: &mut Run<'_, '_>, n: i32) -> R<Option<i64>> {
    if r.param("pdfoutput")? <= 0 {
        return Ok(None);
    }
    let v = r.v;
    let range = allocs_range(r, "shipped_page_obj")?;
    let f = fold_allocs(v, range);
    let Some(&(rt, node, after)) = usize::try_from(n - 1)
        .ok()
        .and_then(|k| f.page_objs.get(k))
        .filter(|o| o.2 > 0)
    else {
        return Ok(None);
    };
    if rt >= 0 {
        return Ok(Some(rt + after));
    }
    let rt = crate::pdfprim::rt_before(r, u64::from_ne_bytes(node.to_ne_bytes()))?;
    Ok(Some(rt + after))
}

/// The fold of the pages' allocations ([`ALLOCS`]) over a range: the
/// objects they made and the fonts the shipouts loaded.
#[derive(Clone, Default)]
struct AllocFold {
    objects: i64,
    ship_fonts: i64,
    /// Each page's object: the read-time count where it shipped (-1:
    /// not in the entry), its shipping node, and the page-side objects
    /// before it plus 2 (0: an object a reference made before it).
    page_objs: Arc<Vec<(i64, i64, i64)>>,
    /// The font names the pages used.
    fonts: Arc<BTreeSet<ValueId>>,
    /// The destinations the pages made.
    dests: Arc<BTreeSet<ValueId>>,
    /// The forms written: those the pages wrote and those read-time
    /// writes wrote before them.
    forms: Arc<BTreeSet<ValueId>>,
    /// The objects the pages wrote into object streams.
    os_written: i64,
    /// The read-time writes into object streams ([`os_write`]).
    rt_os: i64,
    /// Whether the document's transparency group is written.
    png_group: bool,
}

/// The writer's link stack and thread over the pages, as the fold of
/// their mark events ([`mark_events`]) runs them.
#[derive(Default)]
struct MarkState {
    /// Each running link's level, its action's target (kind, id) and
    /// its structure destination (`UNIT`: none).
    links: Vec<(i64, i64, ValueId, ValueId)>,
    /// Running links off (`\\pdfrunninglinkoff`).
    off: bool,
    thread_level: i64,
    thread_running: bool,
    thread_id: Option<ValueId>,
    /// A bead on this page (`last_thread`).
    thread_last: bool,
    threads: BTreeSet<ValueId>,
    /// The pages whose objects a link's action made before they
    /// shipped (`get_obj(obj_type_page, n)`).
    premade: BTreeSet<i64>,
    /// The page being shipped (from 1): its object and those before
    /// exist.
    page: i64,
}

/// What a page's marks made: objects, and of them those written into an
/// object stream where they compress.
struct MarksMade {
    objects: i64,
    compressible: i64,
}

impl MarkState {
    fn page(&mut self, v: &Values, events: &[ValueId], dests: &mut BTreeSet<ValueId>) -> MarksMade {
        let mut made = MarksMade {
            objects: 0,
            compressible: 0,
        };
        self.thread_last = false;
        for &e in events {
            let ys = list_of(v, e);
            let n = |k: usize| ys.get(k).and_then(|&x| v.as_int(x)).unwrap_or(0);
            let id = |k: usize| ys.get(k).copied().unwrap_or(ValueId::UNIT);
            match n(0) {
                0 if !self.off => {
                    let pieces: Vec<(i64, ValueId, ValueId)> = self
                        .links
                        .iter()
                        .filter(|l| l.0 == n(1))
                        .map(|l| (l.1, l.2, l.3))
                        .collect();
                    for (kind, target, sid) in pieces {
                        made.objects += n(2);
                        made.compressible += n(2);
                        if n(2) > 0 {
                            made.objects += self.target(v, kind, target, dests);
                            made.objects += self.target(v, 1, sid, dests);
                        }
                    }
                }
                1 => {
                    self.links.push((n(1), n(2), id(3), id(4)));
                    made.objects += self.target(v, n(2), id(3), dests);
                    made.objects += self.target(v, 1, id(4), dests);
                }
                2 => {
                    self.links.pop();
                }
                3 => self.off = n(1) == 0,
                4 if self.thread_last && self.thread_running && self.thread_level == n(1) => {
                    made.objects += 2 * n(2);
                    made.compressible += n(2);
                    let t = self.thread_id.unwrap_or(ValueId::UNIT);
                    if self.threads.insert(t) {
                        made.objects += 1;
                    }
                }
                5 => {
                    if n(1) != 0 {
                        self.thread_level = n(2);
                        self.thread_running = n(3) != 0;
                        self.thread_id = Some(id(4));
                    }
                    made.objects += 2;
                    made.compressible += 1;
                    if self.threads.insert(id(4)) {
                        made.objects += 1;
                    }
                    self.thread_last = true;
                }
                6 => self.thread_last = false,
                _ => {}
            }
        }
        made
    }

    /// A link piece's action target got (`get_obj` as the piece is
    /// written): an object where it is named first (a page's where it
    /// has not shipped and nothing made it).
    fn target(&mut self, v: &Values, kind: i64, id: ValueId, dests: &mut BTreeSet<ValueId>) -> i64 {
        if id == ValueId::UNIT {
            return 0;
        }
        let new = match kind {
            1 => dests.insert(id),
            2 => self.threads.insert(id),
            3 => {
                let p = v.as_int(id).unwrap_or(0);
                p > self.page && self.premade.insert(p)
            }
            _ => false,
        };
        i64::from(new)
    }
}

type AllocMemo = Mutex<FxHashMap<(u64, u64), AllocFold>>;

/// The objects writing the images a page shows first makes (each
/// image's record: its number, its objects, those in object streams,
/// whether writing it writes the document's transparency group where
/// nothing has: `group`, one object in a stream, numbered where it was
/// read), added to `objects`; those in object streams returned.
fn images_written(
    v: &Values,
    images: &[ValueId],
    seen: &mut BTreeSet<i64>,
    group: &mut bool,
    objects: &mut i64,
) -> i64 {
    let mut os = 0i64;
    for &x in images {
        let ys = list_of(v, x);
        let y = |k: usize| ys.get(k).and_then(|&a| v.as_int(a)).unwrap_or(0);
        if seen.insert(y(0)) {
            *objects += y(1);
            os += y(2);
            if y(3) != 0 && !*group {
                *group = true;
                os += 1;
            }
        }
    }
    os
}

#[allow(
    clippy::too_many_lines,
    reason = "one fold over the pages' records: each record's objects counted in pdfTeX's order"
)]
fn fold_allocs(v: &Values, range: ValueId) -> AllocFold {
    static M: OnceLock<AllocMemo> = OnceLock::new();
    let m = M.get_or_init(|| Mutex::new(FxHashMap::default()));
    let k = (v.epoch(), range.raw());
    if let Some(x) = m.locked().get(&k) {
        return x.clone();
    }
    let mut out = AllocFold::default();
    let mut page_objs: Vec<(i64, i64, i64)> = Vec::new();
    let mut written = 0i64;
    let mut seen: BTreeSet<ValueId> = BTreeSet::new();
    let mut seen_dest: BTreeSet<ValueId> = BTreeSet::new();
    // (the destinations defined: each written once, where first defined;
    // another definition is ignored, pdfTeX's "duplicate ignored")
    let mut defined: BTreeSet<ValueId> = BTreeSet::new();
    let mut seen_ship: BTreeSet<ValueId> = BTreeSet::new();
    let mut seen_forms: BTreeSet<ValueId> = BTreeSet::new();
    let mut seen_images: BTreeSet<i64> = BTreeSet::new();
    let mut seen_raw: BTreeSet<i64> = BTreeSet::new();
    let mut png_group = false;
    let mut ms = MarkState::default();
    let mut pages = 0usize;
    let mut rt_os = 0i64;
    for e in v.seq_to_vec(range) {
        let xs = list_of(v, e);
        // (a name a read-time command used first, [`rt_named`]: an
        // object where none was made before, or a page made, a form
        // written)
        if let [tag, kind, x] = xs[..]
            && v.with_str(tag, |s| s == RT_TAG) == Some(true)
        {
            match int_of(v, kind) {
                RT_FONT => {
                    if seen.insert(x) {
                        out.objects += 1;
                    }
                }
                RT_DEST => {
                    if seen_dest.insert(x) {
                        out.objects += 1;
                    }
                }
                RT_FORM => {
                    seen_forms.insert(x);
                }
                RT_OS => {
                    rt_os += 1;
                }
                _ => {
                    ms.premade.insert(v.as_int(x).unwrap_or(0));
                }
            }
            continue;
        }
        pages += 1;
        let pages = pages - 1;
        let i = |k: usize| xs.get(k).and_then(|&x| v.as_int(x)).unwrap_or(0);
        let l = |k: usize| xs.get(k).map(|&x| list_of(v, x)).unwrap_or_default();
        let pno = i64::try_from(pages).unwrap_or(i64::MAX - 1) + 1;
        ms.page = pno;
        for p in l(11) {
            ms.premade.insert(v.as_int(p).unwrap_or(0));
        }
        // (the fonts and destinations read-time writes named before the
        // page: an object each where none was made before, before the
        // page's own)
        for n in l(6) {
            if seen.insert(n) {
                out.objects += 1;
            }
        }
        for d in l(7) {
            if seen_dest.insert(d) {
                out.objects += 1;
            }
        }
        // (the forms read-time writes wrote: their objects are read-time
        // ones, counted there, [`forms_first_written`])
        seen_forms.extend(l(14));
        // (the page's own object, after its resources' one, unless a
        // reference or a link's action made it before)
        let fixed = if ms.premade.contains(&pno) { 2 } else { i(0) };
        page_objs.push((i(5), i(10), if fixed >= 3 { out.objects + 2 } else { 0 }));
        out.objects += fixed;
        // (a pages-tree node every `pages_tree_kids_max` pages)
        if pages.is_multiple_of(6) {
            out.objects += 1;
        }
        // (the forms the page names that nothing wrote before: written
        // after it, an object for each one's resources)
        let mut forms_written = 0i64;
        for x in l(13) {
            if seen_forms.insert(x) {
                out.objects += 1;
                forms_written += 1;
            }
        }
        for n in l(1) {
            if seen.insert(n) {
                out.objects += 1;
            }
        }
        let mut dests_written = 0i64;
        for d in l(2) {
            if seen_dest.insert(d) {
                out.objects += 1;
            }
            if defined.insert(d) {
                dests_written += 1;
            }
        }
        for f in l(3) {
            if seen_ship.insert(f) {
                out.ship_fonts += 1;
            }
        }
        // (the marks' objects past the fixed ones, `mark_events`: a link
        // piece each, a bead and its rectangle each, a destination,
        // thread or page a piece's action or a bead names first)
        let made = ms.page(v, &l(9), &mut seen_dest);
        out.objects += made.objects;
        // (the images first shown here, written after the page: what
        // writing each makes, `pdf_write_image`)
        // (a read-time write before the page wrote the group, [`RT_PNG_GROUP`])
        png_group |= i(17) != 0;
        let images_os = images_written(
            v,
            &l(15),
            &mut seen_images,
            &mut png_group,
            &mut out.objects,
        );
        // (the read-time writes into object streams before the page
        // count toward a stream's 100; a link piece's, a bead
        // rectangle's and a destination's object go into one too)
        // (the raw objects it names first: their numbers TeX's, read
        // time, but each goes into an object stream with the page)
        let raw_written = l(16)
            .into_iter()
            .filter(|&n| seen_raw.insert(v.as_int(n).unwrap_or(0)))
            .count();
        let raw_written = i64::try_from(raw_written).unwrap_or(0);
        let os = if i(4) > 0 {
            i(4) + made.compressible + dests_written + forms_written + images_os + raw_written
        } else {
            0
        };
        if crate::exec::obs_flag!("PHITEX_ALLOC_TRACE") {
            eprintln!(
                "alloc-fold: page {pno}: os {os} (page {}, marks {}, dests {dests_written}, forms {forms_written}, images {images_os}, raw {raw_written}), written before {written}, read-time os {}, objects {}",
                i(4),
                made.compressible,
                rt_os,
                out.objects
            );
        }
        for _ in 0..os {
            if (written + rt_os) % 100 == 0 {
                out.objects += 1;
            }
            written += 1;
        }
    }
    out.page_objs = Arc::new(page_objs);
    out.fonts = Arc::new(seen);
    out.dests = Arc::new(seen_dest);
    out.forms = Arc::new(seen_forms);
    out.os_written = written;
    out.rt_os = rt_os;
    out.png_group = png_group;
    let mut g = m.locked();
    if g.len() > 1 << 12 {
        g.clear();
    }
    g.insert(k, out.clone());
    out
}

/// The objects the pages shipped before this run made ([`ALLOCS`]): a
/// read-time allocation's number is TeX's count of the read-time ones
/// before it plus this. A fold of the accumulator's range before this
/// node: no round, no loop-back.
pub(crate) fn page_offset(r: &mut Run<'_, '_>) -> R<i64> {
    let v = r.v;
    // (this run's own, not in the range before it)
    let (fonts, dests) = (rt_mine(r, RT_FONT), rt_mine(r, RT_DEST));
    // (none named here: how many objects those pages made, not which. An
    // edit in a page before moves its entry (a font it names, a rule),
    // seldom the count: sample-sigconf's sentence ran the pieces of an
    // `\\immediate\\pdfobj` and of an image again after it, 18 and 11 ms of
    // its 75, for the numbers they had)
    if fonts.is_empty() && dests.is_empty() {
        let n = alloc_count(r, "page_offset", ALLOC_OBJECTS)?;
        if crate::exec::obs_flag!("PHITEX_ALLOC_TRACE") {
            eprintln!(
                "alloc-offset: node {}: the pages' records counted, {n} objects, 0 new read-time",
                r.cx.node().raw()
            );
        }
        return Ok(n);
    }
    let range = allocs_range(r, "page_offset")?;
    let f = fold_allocs(v, range);
    let (fonts, dests) = (Some(v.list(fonts)), Some(v.list(dests)));
    if crate::exec::obs_flag!("PHITEX_ALLOC_TRACE") {
        eprintln!(
            "alloc-offset: node {}: {} pages' records, {} objects, {} new read-time",
            r.cx.node().raw(),
            v.seq_to_vec(range).len(),
            f.objects,
            rt_new(v, &f, fonts, dests)
        );
    }
    Ok(f.objects + rt_new(v, &f, fonts, dests))
}

/// The objects read-time writes made for fonts and destinations they
/// named (`fonts`, `dests`: those of the run's own, [`rt_mine`], where the read
/// is) after the pages of fold `f`: those no page and no read-time
/// write before made.
fn rt_new(v: &Values, f: &AllocFold, fonts: Option<ValueId>, dests: Option<ValueId>) -> i64 {
    let new = |x: Option<ValueId>, seen: &BTreeSet<ValueId>| {
        x.map(|x| list_of(v, x))
            .unwrap_or_default()
            .iter()
            .filter(|n| !seen.contains(n))
            .count()
    };
    i64::try_from(new(fonts, &f.fonts) + new(dests, &f.dests)).unwrap_or(0)
}

/// [`page_offset`] where node `at` is, at its candidate count `c` (a
/// [`crate::pdfprim::REL`] number it made, read in another node): the
/// pages' allocations up to and including it, with those of the pages
/// that fired inside it before `c` (their finishers sit after it,
/// pdfTeX ships them before), and not those firing there later.
pub(crate) fn page_offset_at(r: &mut Run<'_, '_>, at: u64, c: i64) -> R<i64> {
    if at == r.cx.node().raw() {
        return page_offset(r);
    }
    let v = r.v;
    let to = phitex_defuse::NodeId::from_raw(at);
    let mut range = r.cx.fold_through(v.field(ALLOCS), None, to)?;
    let me = i64::from_ne_bytes(at.to_ne_bytes());
    let after = r.cx.fold(v.field(ALLOCS), Some(to), None)?;
    for u in v.seq_to_vec(after) {
        let brk = list_of(v, u)
            .get(12)
            .map(|&b| list_of(v, b))
            .unwrap_or_default();
        if let [pid, k] = brk[..]
            && int_of(v, pid) == me
            && int_of(v, k) < c
        {
            range = v.seq_concat(range, v.seq_unit(u));
        }
    }
    // (what `at` named at read time is in the range through it)
    Ok(fold_allocs(v, range).objects)
}

/// Font `f`'s name number as pdfTeX gives it (`\\pdffontname`): its
/// number in the order of first loads ([`font_number`]) after the fonts
/// the shipouts before this run loaded ([`ALLOCS`]), which pdfTeX
/// numbers as it loads them.
pub(crate) fn font_tag_read(r: &mut Run<'_, '_>, f: i64) -> R<i64> {
    Ok(font_number(r, f)? + alloc_count(r, "font_tag_read", ALLOC_FONTS)?)
}

/// The number TeX gives font `f` (a key, [`crate::fonts::key_of`]): its
/// rank in the order of first loads, the format's fonts first
/// ([`crate::api::FONT_ORDER`]), then the line's `fontload` records
/// before this run in TeX's order ([`order_line`]) and this run's own.
/// Only output reads it (`\\pdffontname`; the writers number the fonts
/// of the whole line the same way).
pub(crate) fn font_number(r: &mut Run<'_, '_>, f: i64) -> R<i64> {
    let v = r.v;
    if f == 0 {
        return Ok(0);
    }
    let format_fonts: Vec<i64> = r
        .get(crate::api::FONT_ORDER)?
        .map(|x| list_of(v, x).iter().map(|&k| int_of(v, k)).collect())
        .unwrap_or_default();
    let mut seen: FxHashMap<i64, i64> = FxHashMap::default();
    for (i, &k) in format_fonts.iter().enumerate() {
        seen.entry(k).or_insert(i64::try_from(i).unwrap_or(0) + 1);
    }
    if let Some(&n) = seen.get(&f) {
        return Ok(n);
    }
    let line = crate::val::cat_to_vec(v, r.cx.fold(v.field(XPAGES), None, None)?);
    let own: Vec<ValueId> = r
        .contribs
        .iter()
        .filter(|(g, _)| *g == v.field(XPAGES))
        .map(|&(_, x)| x)
        .collect();
    let mut n = i64::try_from(seen.len()).unwrap_or(0);
    for x in order_line(v, &line).into_iter().chain(own) {
        if let Some(k) = fontload_key(v, x)
            && !seen.contains_key(&k)
        {
            n += 1;
            seen.insert(k, n);
            if k == f {
                return Ok(n);
            }
        }
    }
    Ok(0)
}

/// The id of `pdftexspace` in the pages written apart (none of the
/// engine's: its fonts are known by their keys, `crate::fonts::key_of`).
pub(crate) const SPACE_FONT: FontId = FontId::MAX - 15;

/// The fixed parts of the exact file the end node reads: the fields
/// reaching it.
pub(crate) struct EndFields {
    pub date: String,
    pub jobname: String,
    pub g2u: Option<ValueId>,
    /// The fonts loaded in all, by key in the order of their first loads
    /// (the format's, then the line's).
    pub fonts: Vec<FontId>,
    /// The format's fonts, key, name and size in the order it loaded them
    /// ([`FontNums::seed`]).
    pub seed: Vec<(FontId, String, i32)>,
    pub info_omit_date: i32,
    /// `\pdfomitcharset` and `\pdfomitinfodict`, read where pdfTeX
    /// writes the fonts and the Info dictionary: at the end.
    pub omit_charset: i32,
    pub omit_info_dict: i32,
    pub suppress_ptex_info: i32,
    /// `\pdfptexuseunderscore`: the Info dictionary's `/PTEX_Fullbanner`
    /// for `/PTEX.Fullbanner`.
    pub ptex_use_underscore: i32,
    /// `\pdfpkresolution`: what a font without a map entry's failure
    /// names ([`phitex_pdf::PdfError::Fail`]).
    pub pk_resolution: i32,
    /// Glyph origins on: the pages the link ships again tell their
    /// glyphs (`crate::origins::keep_shipped`).
    pub origins: bool,
    /// Where the pages' files keep their PNGs' streams: the build's link
    /// takes them from there, decoded and compressed once a build
    /// ([`StreamObjs::memo`]).
    pub pngs: Option<Arc<phitex_pdf::StreamMemo>>,
    /// The build's threads, for the fonts' programs.
    pub threads: usize,
    /// Whether a link after this one may go on from it
    /// ([`crate::Options::one_build`]: none comes).
    pub keep: bool,
}

/// The records between two of the link's kept states ([`LinkMemo`]), at
/// least: a line of `n` records keeps one every `sqrt(n)` (a state's copy
/// grows with the objects before it: one every 8 copied a line of 7000
/// pages' 22000 objects 860 times, 188 ms; an edit replays at most that
/// many records more before a state it can resync on).
const LINK_SNAP: usize = 8;

/// The writer as the link left it after a record (every [`LINK_SNAP`]).
#[derive(Clone)]
struct LinkSnap {
    at: usize,
    st: PdfState,
    /// The writer's digests ([`PdfState::digest_parts`]) and the
    /// characters it used ([`PdfState::used_chars`]): taken when a later
    /// link first compares a writer with this one (most snapshots are
    /// never compared).
    digests: Option<SnapDigests>,
    nums: FontNums,
    forms: Forms,
    /// The read-time object numbers the link numbered otherwise
    /// ([`Reloc`]).
    reloc: Reloc,
    got: usize,
    errors: usize,
    placed: usize,
    shipped: usize,
}

/// Read-time object numbers whose objects the link's writer numbered
/// otherwise, by the number TeX read back: a command after a candidate
/// of its piece where a page fired, whose finisher sits after the piece
/// (the read-time number leaves that page's objects out; the writer,
/// placing the command after the page as pdfTeX ships it, counts them,
/// [`order_line`]). A page's whatsits naming one are shipped with the
/// writer's number.
/// A link's or an annotation's number only PDF bytes name
/// ([`crate::pdfprim::REL`]) is always mapped: the link numbers its object.
/// Keyed by the number as read (a [`crate::pdfprim::REL`] identity has
/// 41 bits and more: `u64` on every target, wasm32's `usize` included).
pub(crate) type Reloc = std::collections::BTreeMap<u64, usize>;

/// A form's whatsits (`data`, from the read-time ones `raw`) with the
/// [`crate::pdfprim::REL`] numbers they name as TeX reads them: a form is
/// written by the link's step for its command, which takes its whatsits
/// as they are, not by a page written apart.
pub(crate) fn form_whatsit_nums(
    r: &mut Run<'_, '_>,
    raw: &[ValueId],
    data: &mut [Option<Whatsit>],
) -> R<Vec<(u64, usize)>> {
    let v = r.v;
    let mut map = Reloc::new();
    for &w in raw {
        let xs = list_of(v, w);
        let at = match xs.first().map(|&k| str_of(v, k)).as_deref() {
            Some("pdf:startlink") => 7,
            Some("pdf:annot") => 6,
            _ => continue,
        };
        // (its count in its node follows the node)
        let k = xs.get(at + 1).map_or(0, |&x| int_of(v, x));
        let t = xs.get(1).map_or(0, |&x| int_of(v, x));
        if t & crate::pdfprim::REL == 0 {
            continue;
        }
        let node = xs
            .get(at)
            .map_or(0, |&x| u64::from_ne_bytes(int_of(v, x).to_ne_bytes()));
        // (as the page's writer numbers it: the pages before the node)
        let n = crate::pdfprim::rel_number(r, node, k, 0)?;
        if let Ok(n) = usize::try_from(n) {
            map.insert(t.cast_unsigned(), n);
        }
    }
    if !map.is_empty() {
        for d in data.iter_mut() {
            if let Some(w) = d.take() {
                *d = Some(relocated(w, &map));
            }
        }
    }
    Ok(map.into_iter().collect())
}

/// Whatsit `w` with its object numbers as the link numbered them.
fn relocated(w: Whatsit, reloc: &Reloc) -> Whatsit {
    let at64 = |n: u64| {
        reloc
            .get(&n)
            .map_or(n, |&m| u64::try_from(m).unwrap_or(u64::MAX))
    };
    let at = |n: usize| {
        u64::try_from(n)
            .ok()
            .and_then(|k| reloc.get(&k))
            .copied()
            .unwrap_or(n)
    };
    match w {
        Whatsit::StartLink {
            objnum,
            width,
            height,
            depth,
            attr,
            action,
        } => Whatsit::StartLink {
            objnum: at64(objnum),
            width,
            height,
            depth,
            attr,
            action,
        },
        Whatsit::Annot {
            objnum,
            width,
            height,
            depth,
            data,
        } => Whatsit::Annot {
            objnum: at64(objnum),
            width,
            height,
            depth,
            data,
        },
        Whatsit::RefObj(n) => Whatsit::RefObj(at(n)),
        Whatsit::RefXForm(n) => Whatsit::RefXForm(at(n)),
        Whatsit::RefXImage(n) => Whatsit::RefXImage(at(n)),
        w => w,
    }
}

/// The object numbers whatsit `w` names (a link's, an annotation's, a
/// reference's).
fn what_objnum(w: &Whatsit) -> Option<u64> {
    match w {
        Whatsit::StartLink { objnum, .. } | Whatsit::Annot { objnum, .. } => Some(*objnum),
        Whatsit::RefObj(n) | Whatsit::RefXForm(n) | Whatsit::RefXImage(n) => u64::try_from(*n).ok(),
        _ => None,
    }
    .filter(|&n| !is_rel(n))
}

/// Whether object number `n` is a read-time one only PDF bytes name
/// ([`crate::pdfprim::REL`]).
fn is_rel(n: u64) -> bool {
    n.cast_signed() & crate::pdfprim::REL != 0
}

/// The [`crate::pdfprim::REL`] numbers whatsit `w` names.
fn rel_objnum(w: &Whatsit) -> Option<u64> {
    match w {
        Whatsit::StartLink { objnum, .. } | Whatsit::Annot { objnum, .. } => Some(*objnum),
        _ => None,
    }
    .filter(|&n| is_rel(n))
}

/// The names a page written apart gives the [`crate::pdfprim::REL`]
/// numbers its whatsits name, `(name, number)`: in order, after every
/// number TeX numbered that it names (the largest of those, first) and
/// every object of the writer it is written on (`floor`, [`base_fold`]:
/// a name one of those had is scheduled there, so the record's link was
/// found scheduled where the line's is not, and the link shipped the
/// page again); the link gives each name the number the line gives its
/// object.
fn apart_names(whats: &PageWhats, floor: usize) -> (usize, Vec<(usize, u64)>) {
    // (a number TeX numbered is one of this file's: no REL bit)
    let named = whats
        .named
        .iter()
        .copied()
        .max()
        .map_or(0, |n| usize::try_from(n).unwrap_or(usize::MAX));
    let from = named.max(floor);
    let aliases = whats
        .rels
        .iter()
        .enumerate()
        .map(|(i, &t)| (from + 1 + i, t))
        .collect();
    (named, aliases)
}

/// The line as the last link read it: its records ([`recs`]), its
/// pages' pieces, the pages each piece's sealed lines are on, and each
/// page's lines' units ([`lines_key`]).
struct LineCache {
    inst: u64,
    xpages: Vec<ValueId>,
    rs: Vec<Rec>,
    pcs: Vec<Option<Arc<PagePiece>>>,
    on: FxHashMap<i64, Vec<usize>>,
    hashes: Vec<Option<Lines>>,
}

static LINE_CACHE: Mutex<Option<LineCache>> = Mutex::new(None);

/// [`LineCache`] of line `xpages` with the pieces' items `units`: the
/// last link's for the same line, its pages on the pieces `changed`
/// taken again (none: all of them).
fn line_cache(
    v: &Values,
    xpages: &[ValueId],
    units: &FxHashMap<i64, ValueId>,
    changed: Option<&FxHashSet<i64>>,
) -> LineCache {
    let last = changed.and_then(|_| {
        LINE_CACHE
            .locked()
            .take()
            .filter(|c| c.inst == v.epoch() && c.xpages == xpages)
    });
    if let (Some(mut c), Some(changed)) = (last, changed) {
        for p in changed {
            for &i in c.on.get(p).into_iter().flatten() {
                c.hashes[i] = c.pcs[i].as_ref().and_then(|pc| lines_key(pc, units));
            }
        }
        if crate::exec::obs_flag!("PHITEX_LINK_CHECK") {
            let all: Vec<Option<Lines>> = c
                .pcs
                .iter()
                .map(|pc| pc.as_ref().and_then(|pc| lines_key(pc, units)))
                .collect();
            assert!(
                all == c.hashes,
                "link check: the pages' lines taken again are not all of them"
            );
        }
        return c;
    }
    let rs = recs(v, xpages);
    let pcs: Vec<Option<Arc<PagePiece>>> = {
        let m = pieces().locked();
        rs.iter()
            .map(|r| match *r {
                Rec::Page(k) => m
                    .get(&(v.instance(), u64::from_ne_bytes(k.to_ne_bytes())))
                    .cloned(),
                _ => None,
            })
            .collect()
    };
    let mut on: FxHashMap<i64, Vec<usize>> = FxHashMap::default();
    for (i, pc) in pcs.iter().enumerate() {
        for &p in pc.iter().flat_map(|pc| &pc.pieces) {
            on.entry(p).or_default().push(i);
        }
    }
    let hashes = pcs
        .iter()
        .map(|pc| pc.as_ref().and_then(|pc| lines_key(pc, units)))
        .collect();
    LineCache {
        inst: v.epoch(),
        xpages: xpages.to_vec(),
        rs,
        pcs,
        on,
        hashes,
    }
}

/// What a link's writer starts from ([`LinkMemo::head`]): the values'
/// epoch, the glyph-to-unicode resource, the date, the jobname, the
/// fonts loaded before the document.
type LinkHead = (u64, u64, String, String, Vec<(FontId, String, i32)>, bool);

/// The last link of the process: its records (by value), each record's
/// chunks, the writer every [`LINK_SNAP`] records, and what it gave the
/// commands; an edit's link copies the records it shares from the start
/// (spec-final §6.2).
struct LinkMemo {
    /// The values' instance and what the writer starts from.
    head: LinkHead,
    ids: Vec<(u64, Option<Lines>)>,
    chunks: Vec<Vec<phitex_pdf::Chunk>>,
    snaps: Vec<LinkSnap>,
    got: Vec<ValueId>,
    errors: Vec<(phitex_pdf::PdfError, i64)>,
    /// The writer after the last record (before the file's end).
    end: LinkSnap,
    /// The record `chunks[0]` is (its earlier records moved out).
    chunk_base: usize,
}

/// A snapshot's digests ([`PdfState::digest_parts`]: but for the
/// object stream's bytes, and those bytes) and the characters its
/// writer used ([`LinkSnap`]).
type SnapDigests = (u128, u128, Vec<(FontId, [bool; 256])>);

impl LinkSnap {
    /// [`LinkSnap::digests`], taken now if not yet.
    fn digests(&mut self) -> &SnapDigests {
        if self.digests.is_none() {
            let st = &mut self.st;
            let (core, os) = st.digest_parts();
            self.digests = Some((core, os, st.used_chars()));
        }
        self.digests.as_ref().expect("taken above")
    }
}

/// How a writer compares with the last link's at a snapshot
/// ([`compare_writer`]).
enum SameWriter {
    /// The same writer: the records from there on are the same bytes.
    Same,
    /// The same but for the characters the pages used: the writer has
    /// used every character the snapshot's had (and maybe more). The
    /// records from there on are the same bytes (the characters used
    /// are read at the file's end only, the fonts' subsets), and the
    /// end's writer is the last link's with these characters added.
    ButChars,
    /// The same but for the bytes of the objects in the object stream
    /// being filled, which only the step writing that stream reads: the
    /// two are the same once that stream is written
    /// ([`PdfState::os_stream`]).
    ButObjectStream,
    /// Another writer.
    Other,
}

/// Whether forms `a` and the snapshot's `b` are the same forms, their
/// whatsits' object numbers as `reloc` numbers them (a writer compared
/// with the snapshot's has its relocation).
fn same_forms(a: &Forms, b: &Forms, reloc: &Reloc) -> bool {
    if a == b {
        return true;
    }
    a.fonts == b.fonts
        && a.whats.len() == b.whats.len()
        && a.whats.iter().zip(&b.whats).all(|((ka, wa), (kb, wb))| {
            ka == kb && (wa == wb || relocated(wa.clone(), reloc) == relocated(wb.clone(), reloc))
        })
}

/// How the writer `st` with `nums`, `forms` and `reloc` compares with
/// the one the last link had at snapshot `sn` ([`finish_exact`]).
fn compare_writer(
    st: &mut PdfState,
    nums: &FontNums,
    forms: &Forms,
    reloc: &Reloc,
    sn: &mut LinkSnap,
) -> SameWriter {
    if *nums != sn.nums || *reloc != sn.reloc || !same_forms(forms, &sn.forms, reloc) {
        return SameWriter::Other;
    }
    // (the snapshot's digests taken once: no copy of its writer)
    let (core, os) = st.digest_parts();
    let (sn_core, sn_os, chars) = sn.digests();
    if core != *sn_core {
        return SameWriter::Other;
    }
    let mine = st.used_chars();
    let covers = chars.iter().all(|(f, c)| {
        mine.iter()
            .find(|m| m.0 == *f)
            .is_some_and(|m| c.iter().zip(&m.1).all(|(&a, &b)| !a || b))
    });
    if !covers {
        SameWriter::Other
    } else if os != *sn_os {
        SameWriter::ButObjectStream
    } else if mine == *chars {
        SameWriter::Same
    } else {
        SameWriter::ButChars
    }
}

/// Why the writer at record `i` is not the last link's there
/// (`PHITEX_LINK_WHY`, observe): the writer's fields that differ, with
/// their first differing lines.
#[cold]
fn link_why(i: usize, st: &PdfState, nums: &FontNums, forms: &Forms, reloc: &Reloc, sn: &LinkSnap) {
    use std::fmt::Write as _;
    // (a field of the writer: a line indented by one level)
    fn fields(s: &str) -> Vec<(String, Vec<&str>)> {
        let mut out: Vec<(String, Vec<&str>)> = Vec::new();
        for l in s.lines() {
            let top = l.starts_with("    ") && !l.starts_with("     ");
            if top || out.is_empty() {
                let name = l.trim().split(':').next().unwrap_or("").to_owned();
                out.push((name, Vec::new()));
            }
            if let Some(f) = out.last_mut() {
                f.1.push(l);
            }
        }
        out
    }
    let a = format!("{st:#?}");
    let b = format!("{:#?}", sn.st);
    let (fa, fb) = (fields(&a), fields(&b));
    let mut msg = format!(
        "link why at record {i}: font numbers {}, reloc {}, forms {}",
        if *nums == sn.nums { "equal" } else { "differ" },
        if *reloc == sn.reloc {
            "equal".to_owned()
        } else {
            format!("differs: {reloc:?} vs {:?}", sn.reloc)
        },
        if same_forms(forms, &sn.forms, reloc) {
            "equal".to_owned()
        } else {
            let first = forms
                .whats
                .iter()
                .zip(&sn.forms.whats)
                .find(|(a, b)| a != b)
                .map_or(String::new(), |(a, b)| format!(", first {a:?} vs {b:?}"));
            format!(
                "differ: {} whatsits and {} fonts vs {} and {}{first}",
                forms.whats.len(),
                forms.fonts.len(),
                sn.forms.whats.len(),
                sn.forms.fonts.len()
            )
        }
    );
    for (n, la) in &fa {
        let Some((_, lb)) = fb.iter().find(|x| x.0 == *n) else {
            let _ = write!(msg, "\n  field {n}: not in the last link's");
            continue;
        };
        if la == lb {
            continue;
        }
        let p = la.iter().zip(lb).take_while(|(x, y)| x == y).count();
        let q = la[p..]
            .iter()
            .rev()
            .zip(lb[p..].iter().rev())
            .take_while(|(x, y)| x == y)
            .count();
        let _ = write!(
            msg,
            "\n  field {n}: lines {}..{} of {} differ (last link's {}..{} of {})",
            p,
            la.len() - q,
            la.len(),
            p,
            lb.len() - q,
            lb.len()
        );
        for l in la[p..la.len() - q].iter().take(6) {
            let _ = write!(
                msg,
                "\n    now  {}",
                l.chars().take(160).collect::<String>()
            );
        }
        for l in lb[p..lb.len() - q].iter().take(6) {
            let _ = write!(
                msg,
                "\n    last {}",
                l.chars().take(160).collect::<String>()
            );
        }
    }
    eprintln!("{msg}");
}

fn link_memo() -> &'static Mutex<Option<LinkMemo>> {
    static M: OnceLock<Mutex<Option<LinkMemo>>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(None))
}

/// Whether a writer's error ends the job, as pdfTeX's `pdftex_fail` and
/// `pdf_error` (`succumb`) do; a huge page is TeX's error (§641), the
/// page flushed and the job going on.
fn fatal_write(e: &phitex_pdf::PdfError) -> bool {
    matches!(
        e,
        phitex_pdf::PdfError::Fail { .. }
            | phitex_pdf::PdfError::Pdf(..)
            | phitex_pdf::PdfError::Font(_)
    )
}

/// What the link made: the file's layout (none: no file), the exact
/// file made from it when asked ([`phitex_pdf::Layout::exact`]).
pub(crate) struct Linked {
    pub layout: Option<phitex_pdf::Layout>,
    /// The file's hash, from its chunks' ([`phitex_pdf::Layout::hash`]).
    pub hash: Option<u64>,
    /// The writer's errors on the pages the link wrote that do not end
    /// the job ([`fatal_write`]'s others: a huge page, a thing not
    /// supported), with the node that shipped the page.
    pub errors: Vec<(phitex_pdf::PdfError, i64)>,
    /// Why the file could not be written (pdfTeX's fatal `pdftex_fail` or
    /// `pdf_error`: a font without a map entry, an image that cannot be
    /// written): no file.
    pub fail: Option<phitex_pdf::PdfError>,
    /// The pages the link placed as their own steps wrote them, and those
    /// it shipped again ([`PdfState::replay_page`]'s refusals).
    pub placed: u64,
    pub shipped: u64,
    /// Each page's identity in the file's order: its key with its sealed
    /// lines ([`lines_key`], hashed): what a viewer compares to find the pages
    /// an edit changed (`crate::api::Build::pages`).
    pub shown: Vec<u64>,
}

/// What a link did with the pages ([`Linked::placed`], `shipped`):
/// `[placed, shipped]`, the end node's contribution
/// (`crate::Build::link_pages`).
pub(crate) const LINKED: &str = "pdf:linked";

/// The exact PDF file, linked (spec-redesign §1 `link`): one writer
/// state from the start, the line's records put on it in order
/// ([`XPAGES`]): a font load numbered ([`FontNums`]); a page's record
/// placed (`PdfState::replay_page`, its objects numbered after every
/// record before it, its fonts' handles mapped and their numbers in its
/// content rewritten), or shipped again from its box where the replay
/// cannot give the walk's bytes; a read-time command's step applied
/// ([`Cmd`]); a document-level command applied ([`apply_doc_op`]).
/// Each record's bytes are chunks; a page's content whose font numbers
/// changed is rewritten and compressed on the executor, the pages apart
/// in parallel (spec-final §6.1); then the tail (the fonts embedded,
/// the pages tree: by the final state's digest) and the cross-reference
/// section, by the prefix sums of the chunks' lengths
/// (`phitex_pdf::Tail::link`).
pub(crate) fn finish_exact(
    v: &Values,
    f: &EndFields,
    xpages: &[ValueId],
    units: &FxHashMap<i64, ValueId>,
    changed: Option<&FxHashSet<i64>>,
    cmds: &CmdMemo,
) -> Linked {
    let out = link(v, f, xpages, units, changed, cmds, f.keep, None);
    if crate::exec::obs_flag!("PHITEX_LINK_CHECK") {
        // (the file linked from the last link's records, and from the
        // start: the same bytes)
        let full = link(v, f, xpages, units, None, cmds, false, None);
        let bytes = |l: &Linked| {
            l.layout
                .as_ref()
                .and_then(|l| l.exact().ok())
                .unwrap_or_default()
        };
        let (a, b) = (bytes(&out), bytes(&full));
        let at = a.iter().zip(b.iter()).take_while(|(x, y)| x == y).count();
        assert!(
            a == b && out.errors == full.errors,
            "link check: the file linked from the last link's records ({} bytes) is not the \
             file linked from the start ({} bytes): they differ from byte {at}",
            a.len(),
            b.len()
        );
        eprintln!(
            "link check: {} bytes, the same linked from the start",
            a.len()
        );
    }
    out
}

/// [`finish_exact`]'s link, from the last link's records (`memo`, kept
/// for the next) or from the start.
#[allow(clippy::too_many_lines)]
#[allow(clippy::too_many_arguments)]
fn link(
    v: &Values,
    f: &EndFields,
    xpages: &[ValueId],
    units: &FxHashMap<i64, ValueId>,
    changed: Option<&FxHashSet<i64>>,
    cmds: &CmdMemo,
    memo: bool,
    alone: Option<&Alone<'_>>,
) -> Linked {
    let none = Linked {
        layout: None,
        hash: None,
        errors: Vec::new(),
        fail: None,
        placed: 0,
        shipped: 0,
        shown: Vec::new(),
    };
    if xpages.is_empty() {
        return none;
    }
    let t0 = std::time::Instant::now();
    let mut st = fresh(v, f.date.clone(), &f.jobname, f.g2u);
    if let Some(m) = &f.pngs {
        st.png_memo_with(m.clone());
    }
    if let Some(a) = alone {
        base_tables(v, a.base, a.fonts, &mut st);
        st.stream_with(a.memo.clone());
        st.start_page_colors(a.colors);
        st.hold_writes();
    }
    let mut forms = Forms::default();
    let mut reloc = Reloc::new();
    let mut nums = FontNums::default();
    nums.seed(&f.seed);
    let mut bytes = PdfBytes::new();
    let mut got: Vec<ValueId> = Vec::new();
    let mut errors: Vec<(phitex_pdf::PdfError, i64)> = Vec::new();
    let (mut placed, mut shipped) = (0usize, 0usize);
    // (the line's records, their pages and their lines' units: the
    // last link's where the line is the same, the hashes of the pages
    // whose pieces' items changed made again, [`LineCache`])
    let LineCache {
        rs,
        pcs,
        on,
        hashes,
        ..
    } = line_cache(v, xpages, units, changed.filter(|_| memo));
    let serials: FxHashMap<u64, Arc<Cmd>> = {
        let m = cmds.locked();
        rs.iter()
            .filter_map(|r| match *r {
                Rec::Cmd(s) => Some(s),
                _ => None,
            })
            .filter_map(|s| m.get(&s).map(|c| (s, c.clone())))
            .collect()
    };
    // (spec-final §6.2: the records the last link of this build placed,
    // the same from the file's start, are not placed again: their chunks
    // are copied, and the writer goes on from the state it had after
    // them, kept every `LINK_SNAP` records)
    // (a page by its key and its sealed lines: a word edited in one of
    // its lines changes those, not the key)
    let mut line = |s: &crate::nodes::Sealed| line_of(v, units, s);
    let ids: Vec<(u64, Option<Lines>)> = xpages
        .iter()
        .zip(&hashes)
        .map(|(x, h)| (x.raw(), h.clone()))
        .collect();
    // (a viewer's identity of each page: a hash, which only says what a
    // viewer shows again)
    let shown: Vec<u64> = rs
        .iter()
        .zip(&ids)
        .filter(|(r, _)| matches!(r, Rec::Page(_)))
        .map(|(_, (x, h))| shown_id(v, ValueId::from_raw(*x), h.as_ref()))
        .collect();
    // (what the writer starts from: the same for the copy to stand)
    let head: LinkHead = (
        v.epoch(),
        f.g2u.map_or(0, ValueId::raw),
        f.date.clone(),
        f.jobname.clone(),
        f.seed.clone(),
        // (origins turned on: the pages the link ships again shipped
        // again for their glyphs)
        f.origins,
    );
    let mut chunks_of: Vec<Vec<phitex_pdf::Chunk>> = Vec::with_capacity(xpages.len());
    let mut snaps: Vec<LinkSnap> = Vec::new();
    let mut start = 0usize;
    // (the last link's memo, taken: an edit's records after the change
    // that are the last link's again, from a writer state equal to the
    // one it had there, are copied too, `resync` below)
    let mut old: Option<LinkMemo> = memo
        .then(|| link_memo().locked().take())
        .flatten()
        .filter(|m| m.head == head);
    if let Some(m) = old.as_mut() {
        let same = m.ids.iter().zip(&ids).take_while(|(a, b)| a == b).count();
        if let Some(sn) = m.snaps.iter().rev().find(|sn| sn.at <= same && sn.at > 0) {
            st = sn.st.clone();
            if let Some(m) = &f.pngs {
                st.png_memo_with(m.clone());
            }
            nums = sn.nums.clone();
            forms = sn.forms.clone();
            reloc = sn.reloc.clone();
            got = m.got[..sn.got].to_vec();
            errors = m.errors[..sn.errors].to_vec();
            (placed, shipped) = (sn.placed, sn.shipped);
            start = sn.at;
            // (moved, not copied: the memo is this link's to replace)
            chunks_of.extend(m.chunks.drain(..start));
            // (in order of their records: split where they pass `start`,
            // the snapshots left in place, not moved one by one)
            snaps = std::mem::take(&mut m.snaps);
            let k = snaps.partition_point(|x| x.at <= start);
            m.snaps = snaps.split_off(k);
            m.chunk_base = start;
        }
    }
    let copied = start;
    let snap_every = LINK_SNAP.max(xpages.len().isqrt());
    let t_pre = t0.elapsed();
    // (each record's bytes from `start` on, a page's content still to
    // be rewritten and compressed among them)
    let mut parts: Vec<Vec<phitex_pdf::Part>> = Vec::with_capacity(xpages.len() - start);
    // (where the records are the last link's again from a writer equal
    // to its own there: the rest copied, spec-final §6.2 past the edit)
    let mut resync: Option<(usize, usize)> = None;
    // (where the writer there had used other characters: those of the
    // pages before, added to the last link's end, [`SameWriter::ButChars`])
    let mut chars_added: Option<Vec<(FontId, [bool; 256])>> = None;
    let mut tries = 0usize;
    // (the records the line and the last link end with alike, and how
    // many more records the last link had: record `i` of the line is
    // its record `i + more` there)
    let (suffix, more) = old.as_ref().map_or((0, 0), |m| {
        let n = m
            .ids
            .iter()
            .rev()
            .zip(ids.iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        (n, m.ids.len().cast_signed() - ids.len().cast_signed())
    });
    // (a writer the same as the last link's but for the object stream
    // being filled: compared again once that stream is written)
    let mut os_wait: Option<usize> = None;
    let (mut t_try, mut t_snap) = (std::time::Duration::ZERO, std::time::Duration::ZERO);
    // (the records' steps: the page's record, its fonts and names, the
    // replay, the parts taken)
    let mut t_step = [std::time::Duration::ZERO; 4];
    // (the records of the pages from `start` on not made yet (an edit's
    // pages whose lines changed), made on the executor side by side
    // before the loop places them in order: a page's record is a pure
    // function of its piece and its lines, [`record_of`]; those the
    // pages' own steps are making are waited for, not made twice)
    {
        let tr = std::time::Instant::now();
        // (not those the line ends with as the last link did: theirs,
        // made already, or copied once the writer is the same there)
        let todo: Vec<usize> = (start..xpages.len() - suffix.min(xpages.len() - start))
            .filter(|&i| {
                v.as_int(xpages[i]).is_some()
                    && pcs[i].is_some()
                    && hashes.get(i).is_some_and(|h| {
                        h.as_ref().is_some_and(|h| {
                            let key =
                                u64::from_ne_bytes(v.as_int(xpages[i]).unwrap_or(0).to_ne_bytes());
                            !record_made(v, key, h)
                        })
                    })
            })
            .collect();
        let n = if todo.len() > 2 {
            crate::exec::threads(None)
        } else {
            1
        };
        if n > 1 {
            let mut ex = crate::exec::Inner(n);
            crate::exec::map_on(&mut ex, todo.len(), &|j| {
                let i = todo[j];
                if let (Some(pc), Some(Some(h))) = (&pcs[i], hashes.get(i)) {
                    let mut line = |s: &crate::nodes::Sealed| line_of(v, units, s);
                    let key = u64::from_ne_bytes(v.as_int(xpages[i]).unwrap_or(0).to_ne_bytes());
                    record_of(v, key, pc, h, &mut line, None);
                }
            });
        }
        crate::timeline::note("link: the pages' records made side by side", tr.elapsed());
    }
    // (the object streams the records fill compressed after the loop,
    // side by side with the pages' contents, not one after another in it)
    st.defer_streams(true);
    for (i, (&x, pc)) in xpages.iter().zip(&pcs).enumerate().skip(start) {
        let tt = std::time::Instant::now();
        if os_wait.is_some_and(|c| st.os_stream() != c) {
            os_wait = None;
        }
        if i > start
            && tries < 8
            && os_wait.is_none()
            && ids.len() - i <= suffix
            && let Some(m) = old.as_mut()
            && let Some(j) = i.checked_add_signed(more)
            && let Some(sn) = m.snaps.iter_mut().find(|sn| sn.at == j)
        {
            match compare_writer(&mut st, &nums, &forms, &reloc, sn) {
                SameWriter::Same => {
                    resync = Some((i, j));
                    t_try += tt.elapsed();
                    break;
                }
                SameWriter::ButChars => {
                    resync = Some((i, j));
                    chars_added = Some(st.used_chars());
                    t_try += tt.elapsed();
                    break;
                }
                SameWriter::ButObjectStream => {
                    os_wait = Some(st.os_stream());
                    if crate::exec::obs_flag!("PHITEX_LINK_WHY") {
                        eprintln!(
                            "link why at record {i}: the same but for object stream {}'s bytes",
                            st.os_stream()
                        );
                    }
                }
                SameWriter::Other => {
                    tries += 1;
                    if crate::exec::obs_flag!("PHITEX_LINK_WHY") {
                        link_why(i, &st, &nums, &forms, &reloc, sn);
                    }
                }
            }
        }
        t_try += tt.elapsed();
        let tt = std::time::Instant::now();
        // (a link that keeps no memo, a page's file of its own, takes no
        // snapshot: none goes on from it)
        if memo && i > start && (i - start).is_multiple_of(snap_every) {
            // (the writer's digests' sums brought up to date first: a
            // later link comparing a writer with this snapshot, or going
            // on from it, hashes only what changed after it, not every
            // object written since the link began)
            st.refresh_digests();
            snaps.push(LinkSnap {
                at: i,
                digests: None,
                st: st.clone(),
                nums: nums.clone(),
                forms: forms.clone(),
                reloc: reloc.clone(),
                got: got.len(),
                errors: errors.len(),
                placed,
                shipped,
            });
        }
        t_snap += tt.elapsed();
        let mut ps: Vec<phitex_pdf::Part> = Vec::new();
        if v.as_int(x).is_some() {
            // a page: no piece in the memo is a page written by a run
            // the engine threw away; nothing to place
            let Some(pc) = pc else {
                if crate::exec::obs_flag!("PHITEX_LINK_WHY") {
                    eprintln!(
                        "link why: record {i} of {}, a page (key {}), has no piece kept",
                        xpages.len(),
                        v.as_int(x).unwrap_or(0).cast_unsigned()
                    );
                }
                return none;
            };
            set_writer_params(&mut st, pc.wparams);
            // its virtual fonts' local fonts numbered where its walk
            // reads them in, after every font loaded before it
            // (a page whose PDF side has not run yet: written here)
            // (its sealed lines from their pieces' units, [`lines_key`])
            let Some(h) = hashes.get(i).cloned().flatten() else {
                if crate::exec::obs_flag!("PHITEX_LINK_WHY") {
                    eprintln!(
                        "link why: record {i} of {}, page {} of node {}: no units of its pieces {:?} (of {:?}, {} units)",
                        xpages.len(),
                        pc.pj,
                        pc.node.cast_unsigned(),
                        pc.pieces
                            .iter()
                            .filter(|p| !units.contains_key(p))
                            .collect::<Vec<_>>(),
                        pc.pieces,
                        units.len()
                    );
                }
                return none;
            };
            let ts = std::time::Instant::now();
            let made = record_of(
                v,
                u64::from_ne_bytes(v.as_int(x).unwrap_or(0).to_ne_bytes()),
                pc,
                &h,
                &mut line,
                None,
            );
            let empty = (phitex_pdf::PageRecord::default(), BTreeSet::new(), 0);
            let made = made.get().unwrap_or(&empty);
            let rec = &made.0;
            t_step[0] += ts.elapsed();
            let ts = std::time::Instant::now();
            let fwd = nums.resolve(&pc.fonts, Some(rec.font_loads()));
            let src = Mapped::new(&pc.fonts, &nums, &fwd);
            let fmap = |g: FontId| fwd.get(&g).copied().unwrap_or(g);
            set_page_params(v, &mut st, &pc.params, pc.margins);
            // (a page alone: its own objects numbered past every number
            // it names, so that none names one of them)
            if let Some(a) = alone {
                pad_objects(&mut st, a.floor);
                st.write_held();
            }
            let n0 = st.objects_numbered();
            // (a page naming an object the link numbered otherwise than
            // TeX read it is shipped with the link's number)
            let moved = pc.whats.named.iter().any(|n| reloc.contains_key(n));
            // (the names the page was written apart with for the
            // read-time numbers only its bytes name: the line's numbers
            // of their objects)
            let floor = made.2;
            let (_, aliases) = apart_names(&pc.whats, floor);
            let tex: FxHashMap<usize, usize> = aliases
                .iter()
                .filter_map(|&(p, t)| reloc.get(&t).map(|&m| (p, m)))
                .collect();
            t_step[1] += ts.elapsed();
            let ts = std::time::Instant::now();
            let res = if moved {
                Err("an object numbered otherwise at read time".to_owned())
            } else if alone.is_some_and(|a| {
                a.bare
                    || (!a.missing.is_empty()
                        && pc.whats.each(v).any(|w| match w {
                            Whatsit::RefXImage(n) | Whatsit::RefXForm(n) => a.missing.contains(&n),
                            _ => false,
                        }))
            }) {
                // (an image or form the page shows that the file lacks:
                // shipped without it, below; an object it only names, a
                // graphics state filled at the document's end, leaves its
                // bytes as the record has them)
                // (a page alone whose colours begin from those the pages
                // before it left: replayed where the record began from
                // them, or from none and pops none of them, as the
                // build's link places it, `PdfState::replay_page`)
                Err("an image or form the file lacks".to_owned())
            } else if tex.len() != aliases.len() {
                Err("an object the line does not number".to_owned())
            } else {
                let at = |n: usize| tex.get(&n).copied().unwrap_or(n);
                // (a page alone writes the forms it shows, as its walk
                // would: the file has no page after it)
                let mut wh = |h: u32, _leaders: bool| {
                    page_whatsit(v, &forms, &pc.whats, h)
                        .filter(|w| alone.is_none_or(|a| a.keeps(w)))
                        .map(|w| relocated(w, &reloc))
                };
                let wh: Option<&mut phitex_pdf::WhatsitSource<'_>> =
                    alone.is_some().then_some(&mut wh);
                let r = st.replay_page(rec, &src, &fmap, &at, None, &mut ps, wh);
                // (origins on: the codes of the forms and images the page
                // left to its placing, as the link has them)
                if f.origins && r.is_ok() {
                    let holes = st.hole_codes(rec, &at);
                    if !holes.is_empty() {
                        crate::origins::keep_holes(v.instance(), shown_id(v, x, Some(&h)), holes);
                    }
                }
                r
            };
            t_step[2] += ts.elapsed();
            if alone.is_some() && crate::exec::obs_flag!("PHITEX_STREAM_TRACE") {
                eprintln!(
                    "stream: page {} {}",
                    pc.pj,
                    match &res {
                        Ok(_) => "replayed".to_owned(),
                        Err(e) => format!("shipped again: {e}"),
                    }
                );
            }
            if res.is_err() {
                // (the node that wrote the page logged the writer's
                // error when it wrote it)
                let mut wh = |h: u32, _leaders: bool| {
                    page_whatsit(v, &forms, &pc.whats, h)
                        .filter(|w| alone.is_none_or(|a| a.keeps(w)))
                        .map(|w| relocated(w, &reloc))
                };
                // (origins on: the page's glyphs as this writer shows
                // them, which knows the forms and images it draws that
                // the writer the page was written apart on did not)
                let gid = shown_id(v, x, Some(&h));
                let inst = v.instance();
                let out = f.origins.then(|| {
                    let (r, out) = crate::origins::Recorder::new();
                    st.set_tap(Some(Box::new(r)));
                    out
                });
                if let Some(Err(e)) = with_page_box(v, pc, &h, &mut line, |bx| {
                    st.ship_out_with(bx, &src, &mut wh)
                }) {
                    errors.push((e, pc.node));
                }
                if let Some(out) = out {
                    drop(st.set_tap(None));
                    if let Some(g) = out.locked().take() {
                        crate::origins::keep_shipped(inst, gid, g);
                    }
                }
                shipped += 1;
            } else {
                // (an image the placed page holds that the writer could
                // not write: the job's error, as where it ships it)
                if let Some(e) = st.take_error() {
                    errors.push((e, pc.node));
                }
                placed += 1;
            }
            // (a page's file of its own: PHITEX_STREAM_TRACE's, above)
            if alone.is_none() && crate::exec::obs_flag!("PHITEX_PDF_TRACE") {
                eprintln!(
                    "  link page {} (shipped by node {}): objects {n0} -> {} ({})",
                    pc.pj,
                    u64::from_ne_bytes(pc.node.to_ne_bytes()),
                    st.objects_numbered(),
                    match &res {
                        Ok(r) => format!(
                            "replayed{}",
                            r.as_deref().map_or(String::new(), |r| format!(", {r}"))
                        ),
                        Err(e) => format!("shipped again: {e}"),
                    }
                );
            }
        } else {
            let xs = list_of(v, x);
            match xs.first().map(|&k| str_of(v, k)).as_deref() {
                Some("cmd") => {
                    let key = xs.get(1).copied().unwrap_or(ValueId::UNIT);
                    let serial = xs
                        .get(2)
                        .map_or(0, |&s| u64::from_ne_bytes(int_of(v, s).to_ne_bytes()));
                    let Some(c) = serials.get(&serial) else {
                        if crate::exec::obs_flag!("PHITEX_LINK_WHY") {
                            eprintln!(
                                "link why: record {i} of {}, command {serial}, is not kept",
                                xpages.len()
                            );
                        }
                        return none;
                    };
                    set_writer_params(&mut st, c.wparams);
                    let fwd = nums.resolve(&c.fonts, None);
                    let src = Mapped::new(&c.fonts, &nums, &fwd);
                    let rt = xs.get(3).map_or(0, |&n| int_of(v, n));
                    // (a page alone: the command's object given the number
                    // TeX gave it, as the build's file has it)
                    let own = alone.filter(|_| rt > 0 && rt & crate::pdfprim::REL == 0);
                    if own.is_some() {
                        pad_objects(&mut st, usize::try_from(rt - 1).unwrap_or(0));
                    }
                    let out = c.step.apply(&mut st, &mut forms, &src, &reloc);
                    if let Some(a) = own
                        && out.nums.first() != Some(&rt)
                    {
                        a.landed.set(false);
                    }
                    if let (rt @ 1.., Some(&m)) = (rt, out.nums.first())
                        && let Ok(m) = usize::try_from(m)
                        && i64::try_from(m).ok() != Some(rt)
                    {
                        reloc.insert(rt.cast_unsigned(), m);
                    }
                    if crate::exec::obs_flag!("PHITEX_PDF_TRACE") {
                        eprintln!(
                            "  link command {serial} of node {}: {:?} (objects {})",
                            c.node,
                            out,
                            st.objects_numbered()
                        );
                    }
                    got.push(v.list(vec![key, out.value(v)]));
                }
                Some("fontload") => {
                    let name = xs.get(1).map(|&n| str_of(v, n)).unwrap_or_default();
                    let size = xs.get(2).map_or(0, |&n| int_of(v, n));
                    let id = xs.get(3).map_or(0, |&n| int_of(v, n));
                    nums.load(
                        FontId::try_from(id).unwrap_or(0),
                        &name,
                        i32::try_from(size).unwrap_or(0),
                    );
                }
                _ => {
                    if let Some(wp) = doc_op_params(v, x) {
                        set_writer_params(&mut st, wp);
                    }
                    apply_doc_op(v, &mut st, x);
                }
            }
        }
        let ts = std::time::Instant::now();
        st.take_parts(&mut ps);
        parts.push(ps);
        t_step[3] += ts.elapsed();
    }
    st.defer_streams(false);
    let t_loop = t0.elapsed();
    crate::timeline::note(
        &format!(
            "link: records {start}..{} replayed ({tries} resync tries)",
            resync.map_or(xpages.len(), |r| r.0)
        ),
        t_loop.saturating_sub(t_pre),
    );
    crate::timeline::note("link: the resync tries", t_try);
    crate::timeline::note("link: the writer's snapshots", t_snap);
    crate::timeline::note("link: the pages' records", t_step[0]);
    crate::timeline::note("link: the pages' fonts and names", t_step[1]);
    crate::timeline::note("link: the pages replayed", t_step[2]);
    crate::timeline::note("link: the parts taken", t_step[3]);
    // (spec-final §6.1: the pages' contents whose font numbers moved,
    // rewritten and compressed apart, on the executor)
    let t_parts = std::time::Instant::now();
    let jobs: Vec<(usize, usize)> = parts
        .iter()
        .enumerate()
        .flat_map(|(i, ps)| {
            ps.iter()
                .enumerate()
                .filter(|(_, p)| matches!(p, phitex_pdf::Part::Content { .. }))
                .map(move |(k, _)| (i, k))
        })
        .collect();
    let done: Vec<phitex_pdf::Chunk> = {
        // (an edit's page or two: here, no threads started for them)
        let n = if jobs.len() > 2 {
            crate::exec::threads(None)
        } else {
            1
        };
        let mut ex = crate::exec::Inner(n);
        crate::exec::map_on(&mut ex, jobs.len(), &|j| {
            let (i, k) = jobs[j];
            parts[i][k].clone().resolve()
        })
    };
    let mut done = done.into_iter();
    let mut rewritten = 0usize;
    for ps in parts {
        let mut cs = Vec::with_capacity(ps.len());
        for p in ps {
            cs.push(match p {
                phitex_pdf::Part::Bytes(c) => c,
                phitex_pdf::Part::Content { .. } => {
                    rewritten += 1;
                    done.next().unwrap_or_else(|| p.resolve())
                }
            });
        }
        chunks_of.push(cs);
    }
    let t_parts = t_parts.elapsed();
    let t_after = std::time::Instant::now();
    let mut resynced = 0usize;
    if let Some((i, j)) = resync
        && let Some(mut m) = old.take()
        && let Some(sn) = m.snaps.iter().find(|sn| sn.at == j)
    {
        let (sg, se, sp, ss) = (sn.got, sn.errors, sn.placed, sn.shipped);
        resynced = xpages.len() - i;
        chunks_of.extend(m.chunks.drain(j - m.chunk_base..));
        // (the last link's snapshots from there on, at this line's
        // records and counts)
        let (g0, e0, p0, s0) = (got.len(), errors.len(), placed, shipped);
        // (each with the characters this line's records before `i` used
        // and the last link's before `j` did not, as the end's writer
        // below: a later link starting from one of them starts from the
        // characters this line's pages used, not the last link's)
        snaps.extend(m.snaps.into_iter().filter(|x| x.at >= j).map(|mut x| {
            if let Some(c) = &chars_added {
                x.st.add_used_chars(c);
                if let Some(d) = x.digests.as_mut() {
                    d.2 = x.st.used_chars();
                }
            }
            x.at = x.at - j + i;
            x.got = x.got - sg + g0;
            x.errors = x.errors - se + e0;
            x.placed = x.placed - sp + p0;
            x.shipped = x.shipped - ss + s0;
            x
        }));
        got.extend(m.got[sg..].iter().copied());
        errors.extend(m.errors.drain(se..));
        placed += m.end.placed - sp;
        shipped += m.end.shipped - ss;
        st = m.end.st;
        nums = m.end.nums;
        forms = m.end.forms;
        reloc = m.end.reloc;
        if let Some(c) = &chars_added {
            st.add_used_chars(c);
        }
    }
    let t_resync = t_after.elapsed();
    for c in chunks_of.iter().flatten() {
        bytes.push(c.clone());
    }
    let t_bytes = t_after.elapsed();
    // (the end's snapshot, its digests' sums brought up to date: kept for
    // the next link, a link that keeps none takes neither)
    if memo {
        st.refresh_digests();
    }
    let t_digests = t_after.elapsed();
    let end = memo.then(|| LinkSnap {
        at: xpages.len(),
        digests: None,
        st: st.clone(),
        nums: nums.clone(),
        forms: forms.clone(),
        reloc: reloc.clone(),
        got: got.len(),
        errors: errors.len(),
        placed,
        shipped,
    });
    let t_end = t_after.elapsed();
    if let Some(end) = end {
        *link_memo().locked() = Some(LinkMemo {
            head,
            ids,
            chunks: chunks_of,
            snaps,
            got: got.clone(),
            errors: errors.clone(),
            end,
            chunk_base: 0,
        });
    }
    {
        use crate::timeline::note;
        note("link: linked: before the records", t_pre);
        note("link: linked: the records", t_loop.saturating_sub(t_pre));
        note(
            "link: linked: after them (the tail, the xref, the bytes)",
            t0.elapsed().saturating_sub(t_loop),
        );
        note("link: after: the last link's taken (resync)", t_resync);
        note("link: after: the chunks", t_bytes.saturating_sub(t_resync));
        note(
            "link: after: the state's digests",
            t_digests.saturating_sub(t_bytes),
        );
        note(
            "link: after: the end's snapshot",
            t_end.saturating_sub(t_digests),
        );
        note(
            "link: after: kept for the next link",
            t_after.elapsed().saturating_sub(t_end),
        );
    }
    if crate::exec::prof_flag!("PHITEX_TEX_TIME") {
        eprintln!(
            "pdf link: {copied} of {} records copied from the last link, {resynced} more after the change; {rewritten} page contents rewritten in {t_parts:?}; before the records {t_pre:?}, records {:?}, after them {:?}",
            xpages.len(),
            t_loop.saturating_sub(t_pre),
            t0.elapsed().saturating_sub(t_loop)
        );
    }
    // the fonts loaded after the last record (none but a load without
    // its record)
    nums.end(&f.fonts);
    if let Some(c) = st.flush_chunk() {
        bytes.push(c);
    }
    st.params_mut().info_omit_date = f.info_omit_date;
    st.params_mut().omit_charset = f.omit_charset;
    st.params_mut().omit_info_dict = f.omit_info_dict;
    st.params_mut().suppress_ptex_info = f.suppress_ptex_info;
    st.params_mut().ptex_use_underscore = f.ptex_use_underscore;
    st.params_mut().pk_resolution = f.pk_resolution;
    // the end of the file: its objects (the fonts embedded, the pages
    // tree, ...) a function of the state alone, kept by its digest (an
    // edit that changes no font, page count or table writes them once);
    // then the chunks placed by their lengths' prefix sums and the
    // cross-reference section
    // (a page's file of its own, [`page_alone`], neither keeps one nor
    // finds one kept: its state is its own, and its digest, every object
    // formatted, would cost the page more than its tail)
    let key = memo.then(|| st.digest());
    let t1 = std::time::Instant::now();
    let kept = key.and_then(|k| tails().locked().get(&k).cloned());
    let tail = match kept {
        Some(t) => Ok(Some(t)),
        None => st
            .tail_on((f.threads > 1).then_some(&|n, each| {
                let mut ex = crate::exec::Inner(f.threads.min(n));
                crate::exec::Fan::for_each(&mut ex, n, each);
            }))
            .map(|t| {
                let t = t.map(Arc::new);
                if memo
                    && let Some(t) = &t
                    && let Some(k) = key
                {
                    tails().locked().insert(k, t.clone());
                }
                t
            }),
    };
    let t2 = std::time::Instant::now();
    // (the file's layout: the exact file, its cross-reference section
    // by the chunks' places, made when asked, `phitex_pdf::Layout::exact`)
    // (a tail that fails is the job's fatal error, `Linked::fail`, never
    // a file left out unsaid)
    let (tail, fail) = match tail {
        Ok(t) => (t, None),
        Err(e) => (None, Some(e)),
    };
    // (a page's write that fails as pdfTeX's `pdftex_fail` or `pdf_error`
    // do, an image that cannot be written among them, ends the job there:
    // that error, no file, none of the errors after it)
    let (tail, fail) = match errors.iter().position(|(e, _)| fatal_write(e)) {
        Some(i) => {
            let (e, _) = errors.remove(i);
            errors.truncate(i);
            (None, Some(e))
        }
        None => (tail, fail),
    };
    let layout = tail.map(|t| phitex_pdf::Layout::new(t, bytes));
    let hash = layout.as_ref().map(phitex_pdf::Layout::hash);
    if crate::exec::prof_flag!("PHITEX_TEX_TIME") {
        eprintln!(
            "pdf link: {} records, {placed} pages placed, {shipped} shipped again, {} commands; \
             line {:?}, tail {:?}, {} bytes before the cross-reference section in {:?}",
            xpages.len(),
            got.len(),
            t1 - t0,
            t2 - t1,
            layout.as_ref().map_or(0, phitex_pdf::Layout::len),
            t0.elapsed()
        );
    }
    if memo {
        *LINE_CACHE.locked() = Some(LineCache {
            inst: v.epoch(),
            xpages: xpages.to_vec(),
            rs,
            pcs,
            on,
            hashes,
        });
    }
    Linked {
        layout,
        hash,
        errors,
        fail,
        placed: u64::try_from(placed).unwrap_or(0),
        shipped: u64::try_from(shipped).unwrap_or(0),
        shown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Of the objects a page's resources name, those of a kind its
    /// content draws with are needed; the rest only named. Pgf's on every
    /// page: a page drawing with no graphics state needs none.
    #[test]
    fn resources_needed_by_the_kinds_drawn_with() {
        let res = b"/ExtGState 5 0 R /Pattern 6 0 R /ColorSpace << /pgfprgb [/Pattern /DeviceRGB] /X 9 0 R >> /Shading << /S1 7 0 R >> /Foo 8 0 R";
        let run = |c: &[u8]| {
            let (mut need, mut named, mut dicts) = (Vec::new(), Vec::new(), Vec::new());
            resource_refs(res, c, !c.is_empty(), &mut need, &mut named, &mut dicts);
            need.sort_unstable();
            named.sort_unstable();
            (need, named)
        };
        assert_eq!(
            run(b"BT /F1 10 Tf (gs) Tj ET 0 0 m 1 1 l S"),
            (vec![5, 8], vec![6, 7, 9])
        );
        assert_eq!(run(b"0 0 m 1 1 l S"), (vec![8], vec![5, 6, 7, 9]));
        // (of a kind drawn with, the entries the content names: no `/S1`,
        // no `/X`)
        assert_eq!(
            run(b"/Pattern cs /P1 scn 0 0 1 1 re f"),
            (vec![6, 8], vec![5, 7, 9])
        );
        assert_eq!(
            run(b"/X cs /S1 scn 0 0 1 1 re f"),
            (vec![6, 7, 8, 9], vec![5])
        );
        assert_eq!(run(b"/S1 sh /G gs"), (vec![5, 7, 8], vec![6, 9]));
        // (no content kept: every kind)
        assert_eq!(run(b""), (vec![5, 6, 7, 8, 9], vec![]));
    }

    /// A file's text as bytes is one shared copy (every `\pdfximage` of
    /// a page of one PDF keeps it in its record): the same allocation
    /// for the same text, its bytes the characters'.
    #[test]
    fn a_files_bytes_are_one_shared_copy() {
        let v = Values::new();
        let t = v.str("%PDF-1.5\n\u{e9}\u{ff}");
        let (a, b) = (text_bytes(&v, t), text_bytes(&v, t));
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!(&*a, b"%PDF-1.5\n\xe9\xff");
    }

    #[test]
    fn a_command_record_carries_its_read_time_number() {
        // (the link reads the number from the record, `["cmd", key,
        // serial, n]`; a record without one is a command all the same)
        let v = Values::new();
        let tags = [v.str("cmd"), v.str("cand"), v.str("fontload")];
        let with = v.list(vec![v.str("cmd"), v.int(3), v.int(7), v.int(42)]);
        let without = v.list(vec![v.str("cmd"), v.int(3), v.int(7)]);
        assert_eq!(rec_of(&v, with, &tags), Rec::Cmd(7));
        assert_eq!(rec_of(&v, without, &tags), Rec::Cmd(7));
    }

    /// Two commands whose serials' hash meets (forced: both given one
    /// serial) are two commands under two serials; the same command
    /// again is under its serial again. (A serial was the hash alone: the
    /// second command took the first's place, the link ran it for both.)
    #[test]
    fn commands_whose_serials_meet_stay_apart() {
        let memo = CmdMemo::default();
        let cmd = |input: u64, n: i32| Cmd {
            step: Step::PageRef { n },
            fonts: Fonts::default(),
            wparams: [0; 6],
            words: vec![1, 1, input].into(),
            node: 1,
            input: None,
        };
        let a = remember_cmd(&memo, 99, cmd(10, 1));
        let b = remember_cmd(&memo, 99, cmd(20, 2));
        assert_eq!(a, 99);
        assert_ne!(a, b);
        assert_eq!(remember_cmd(&memo, 99, cmd(20, 2)), b);
        assert_eq!(remember_cmd(&memo, 99, cmd(10, 1)), a);
        let m = memo.locked();
        assert_eq!(*m[&a].words, [1, 1, 10]);
        assert_eq!(*m[&b].words, [1, 1, 20]);
    }
}
