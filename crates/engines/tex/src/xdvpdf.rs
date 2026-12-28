//! XeTeX's PDF written from the shipped pages (docs/spec-xetex.md §6):
//! the file `xelatex` makes (xetex, then `xdvipdfmx -q -E`), with no XDV
//! written or read.
//!
//! The end node walks each page as XeTeX's `ship_out` does
//! (`phitex_dvi`'s writer, told to keep no bytes and to say each
//! operation instead) and xdvipdfmx's interpreter runs the operations
//! (`phitex_xdvipdfmx::api::Session::page_ops`): its registers, its
//! fonts' widths and its arithmetic place everything, so the PDF is the
//! one the XDV would give. The pages are a fold over one xdvipdfmx
//! session (its object numbers, font usage and object streams carry from
//! page to page), so the link keeps the session and the walk's writer
//! before each page; an edit goes on from the state before its first
//! changed page, the pages before it keep their bytes, and a build whose
//! pages are all the last one's keeps the last file. The end (the fonts,
//! the document's objects, the cross-reference stream) is written after
//! the last page, as xdvipdfmx writes it.
//!
//! The result is a [`phitex_pdf::Layout`] like pdfTeX's link: the pages'
//! chunks, the end, each object's place, so a watch writes update
//! sections and the exact file when idle (`phitex_pdf::Updater`).
//!
//! A watch's edit is linked live ([`XdvPdf::live`]): xdvipdfmx numbers
//! its objects in page order, so a page that gains or loses one would
//! renumber every page after it and the exact link interprets them all
//! again. Instead the pages whose operations changed since the last exact
//! file are written again after its last page, from the session it left
//! there (`Session::reship`: the page keeps its page object, its new
//! objects are numbered past the file's `/Size`), and the end is written
//! again; the update section holds those pages and what the end changed,
//! and the other pages are not walked or interpreted. A page is written
//! so where it is the page first written ([`PageState`], the specials
//! whose effect is on the document); else the exact link. The exact file
//! of a live layout is made when the watch is idle
//! ([`phitex_pdf::Layout::live`]), from the pages decoded and kept, and is
//! the base the next edits are linked live from.
//!
//! The files xdvipdfmx reads (its maps, fonts, the document's pictures)
//! are the host's, read through a log: a later link checks that each
//! answer is still the same before it keeps anything it made from them.

use std::sync::{Arc, Mutex};

use phitex_defuse::{Ctx, Stop, ValueId, Values};
use phitex_dvi::{DviWriter, Op};
use phitex_xdvipdfmx::api::{Graft, Options as DpxOptions, Session};
use phitex_xdvipdfmx::direct::PageState;
use phitex_xdvipdfmx::io::{Files, Format};
use phitex_xdvipdfmx::pdfdoc::EndRec;
use phitex_xdvipdfmx::specials::Again;

use crate::exec::LockWait as _;
use crate::val::{int_of, str_of};

/// The job's binding of its date, in seconds (`SOURCE_DATE_EPOCH`, else
/// the time the job began), and its zone, in minutes: the PDF's dates and
/// `/ID` seed.
pub(crate) const EPOCH: &str = "epoch";

/// [`crate::XeTeX::pdf`]: the PDF made from the pages, as `xelatex` has
/// `xdvipdfmx -q -E -o NAME.pdf` make it of its XDV.
#[derive(Clone)]
pub struct XdvPdf {
    /// The PDF's name as xdvipdfmx is given it (`-o`): the font subsets'
    /// tags and `/ID` hash it.
    pub name: String,
    /// The job's clock ([`crate::Options::epoch`]) and its zone
    /// ([`crate::Options::epoch_zone`]): the PDF's dates and the seed of
    /// `/ID`.
    pub date: (i64, i32),
    /// dvipdfmx's files, a fresh view for each link (the document's
    /// pictures read as they are now).
    pub files: Arc<dyn Fn() -> Arc<dyn Files> + Send + Sync>,
    /// A watch's file, written as update sections: an edit's link writes
    /// the pages that changed again after the last exact file's, and the
    /// exact file is made when asked ([`phitex_pdf::Layout::live`]).
    pub live: bool,
}

/// What the link's state depends on beyond the pages: the values'
/// table, `\mag`, the preamble's comment, the PDF's name and date. Not
/// the fonts' numbers (TeX's, in the order it loaded them): the file says
/// none, xdvipdfmx finds a font defined by its number and no more, and so
/// the writer here keeps the fonts' own ids for them. Numbered as TeX
/// does, an edit that loaded a font earlier renumbered the others, and the
/// link began again at the first page.
#[derive(Clone, PartialEq, Eq)]
struct Head {
    inst: u64,
    mag: i32,
    comment: String,
    name: String,
    date: (i64, i32),
}

/// A question xdvipdfmx asked the host's files.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Asked {
    Find(Vec<u8>, Format, Vec<u8>),
    Read(Vec<u8>),
    Filter(Vec<u8>, Vec<u8>, i32),
    GsFont(Vec<u8>),
}

/// Its answer; a file read, with its stamp taken before it was read
/// ([`Files::stamp`]; none: the host has none).
#[derive(Clone)]
enum Answer {
    Path(Option<Vec<u8>>),
    Bytes(Option<Arc<[u8]>>),
    Read(Option<Arc<[u8]>>, Option<Vec<u8>>),
}

impl Answer {
    fn same(&self, o: &Answer) -> bool {
        match (self, o) {
            (Answer::Path(a), Answer::Path(b)) => a == b,
            (Answer::Bytes(a) | Answer::Read(a, _), Answer::Bytes(b) | Answer::Read(b, _)) => {
                match (a, b) {
                    (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a == b,
                    (None, None) => true,
                    _ => false,
                }
            }
            _ => false,
        }
    }
}

/// The questions asked since the link's start was made, with their
/// answers.
type Log = Arc<Mutex<crate::FxHashMap<Asked, Answer>>>;

/// The host's files, each question and its answer logged.
struct Logged {
    files: Arc<dyn Files>,
    log: Log,
}

impl Files for Logged {
    fn find(&self, name: &[u8], format: Format, progname: &[u8]) -> Option<Vec<u8>> {
        let r = self.files.find(name, format, progname);
        self.log.locked().insert(
            Asked::Find(name.to_vec(), format, progname.to_vec()),
            Answer::Path(r.clone()),
        );
        r
    }

    fn read(&self, path: &[u8]) -> Option<Arc<[u8]>> {
        // (the stamp before the bytes: a change between the two moves the
        // stamp the next link compares, never hides behind it)
        let stamp = self.files.stamp(path);
        let r = self.files.read(path);
        self.log
            .locked()
            .insert(Asked::Read(path.to_vec()), Answer::Read(r.clone(), stamp));
        r
    }

    fn stamp(&self, path: &[u8]) -> Option<Vec<u8>> {
        self.files.stamp(path)
    }

    fn apply_filter(&self, template: &[u8], input: &[u8], version: i32) -> Option<Arc<[u8]>> {
        let r = self.files.apply_filter(template, input, version);
        self.log.locked().insert(
            Asked::Filter(template.to_vec(), input.to_vec(), version),
            Answer::Bytes(r.clone()),
        );
        r
    }

    fn gs_font(&self, name: &[u8]) -> Option<Arc<[u8]>> {
        let r = self.files.gs_font(name);
        self.log
            .locked()
            .insert(Asked::GsFont(name.to_vec()), Answer::Bytes(r.clone()));
        r
    }

    fn kept(&self, file: &Arc<[u8]>, what: &[u8], variant: &[u8]) -> Option<Arc<[u8]>> {
        let k = kept_key(file, what);
        kept()
            .locked()
            .get(&k)
            .filter(|e| Arc::ptr_eq(&e.0, file) && *e.1 == *variant)
            .map(|e| e.2.clone())
    }

    fn keep(&self, file: &Arc<[u8]>, what: &[u8], variant: &[u8], made: Arc<[u8]>) {
        let k = kept_key(file, what);
        kept()
            .locked()
            .insert(k, (file.clone(), Arc::from(variant), made));
    }
}

/// What xdvipdfmx made of a file's bytes alone (`Files::keep`: a font's
/// subset of a glyph set), by the file (its bytes' place, held: the same
/// file while it is) and what it is, the last variant only (a page's file
/// of its own and the build's file make the subset of the same glyphs;
/// one of fewer, an earlier page's, is no one's once the set grew).
type Kept = Mutex<crate::FxHashMap<(usize, usize, Vec<u8>), (Arc<[u8]>, Arc<[u8]>, Arc<[u8]>)>>;

fn kept() -> &'static Kept {
    static K: std::sync::OnceLock<Kept> = std::sync::OnceLock::new();
    K.get_or_init(Kept::default)
}

fn kept_key(file: &Arc<[u8]>, what: &[u8]) -> (usize, usize, Vec<u8>) {
    (file.as_ptr() as usize, file.len(), what.to_vec())
}

/// Whether every logged question has the same answer from `files`. A
/// file read whose stamp ([`Files::stamp`]) is the one it had when read
/// is the same file, not read again; one whose stamp moved is read and
/// compared, and its new stamp logged when its bytes are the same.
fn still(log: &Log, files: &dyn Files) -> bool {
    let asked: Vec<(Asked, Answer)> = log
        .locked()
        .iter()
        .map(|(q, a)| (q.clone(), a.clone()))
        .collect();
    let mut restamped = Vec::new();
    let same = asked.iter().all(|(q, a)| {
        let now = match (q, a) {
            (Asked::Read(p), Answer::Read(_, Some(was))) => {
                let stamp = files.stamp(p);
                if stamp.as_ref() == Some(was) {
                    return true;
                }
                let r = files.read(p);
                let same = Answer::Bytes(r).same(a);
                if same && let Some(s) = stamp {
                    restamped.push((q.clone(), a.clone(), s));
                }
                return same;
            }
            (Asked::Find(n, f, p), _) => Answer::Path(files.find(n, *f, p)),
            (Asked::Read(p), _) => Answer::Bytes(files.read(p)),
            (Asked::Filter(t, i, v), _) => Answer::Bytes(files.apply_filter(t, i, *v)),
            (Asked::GsFont(n), _) => Answer::Bytes(files.gs_font(n)),
        };
        now.same(a)
    });
    if same {
        let mut l = log.locked();
        for (q, a, s) in restamped {
            if let Answer::Read(b, _) = a {
                l.insert(q, Answer::Read(b, Some(s)));
            }
        }
    }
    same
}

/// A page as the walk ships it, decoded from its value once and kept
/// while the page is the same: its box, counts, margins, paper and
/// `\special`s (by the handle the walk asks for), so a page is walked
/// again (an exact file made at idle, [`phitex_pdf::Layout::live`])
/// without the values it came from.
struct Walk {
    /// The page's identity (`crate::origins` keeps its glyphs by it).
    id: u64,
    /// None: a page the walk doesn't ship (§641's).
    bx: Option<phitex_typeset::node::BoxNode>,
    counts: [i32; 10],
    offsets: (i32, i32),
    size: (i32, i32),
    specials: Vec<Option<Vec<u8>>>,
    /// The pieces its sealed lines came from
    /// ([`crate::assemble::filled_pieces`]): its own nodes to the glyph
    /// origins' matcher.
    pieces: Option<Arc<[i64]>>,
}

impl Walk {
    /// A page not shipped.
    fn none() -> Walk {
        Walk {
            id: 0,
            bx: None,
            counts: [0; 10],
            offsets: (0, 0),
            size: (0, 0),
            specials: Vec::new(),
            pieces: None,
        }
    }

    fn of(v: &Values, page: ValueId) -> Walk {
        let parts = crate::assemble::dvi_parts(v, page);
        let (bx, counts, specials) = match parts {
            Some((bx, counts, whats)) => {
                let n = u32::try_from(whats.len()).unwrap_or(u32::MAX);
                let specials = (0..n)
                    .map(|h| crate::assemble::special_of(v, &whats, h, true))
                    .collect();
                (Some(bx), counts, specials)
            }
            None => (None, [0; 10], Vec::new()),
        };
        Walk {
            id: v.stable_raw(page),
            bx,
            counts,
            offsets: crate::assemble::dvi_offsets(v, page),
            size: crate::assemble::xdv_page_size(v, page),
            specials,
            pieces: crate::assemble::filled_pieces(v, page),
        }
    }
}

/// The fonts' definitions by TeX's font number.
type Defs = phitex_defuse::FxHashMap<u32, phitex_dvi::FontDef>;

/// Page `p` walked on `w` (XeTeX's `ship_out`): its operations, none for
/// a page not shipped; with `origins` (the values' instance), its glyphs
/// kept by its identity (`crate::origins`).
fn walk(w: &mut DviWriter, p: &Walk, defs: &Defs, origins: Option<u64>) -> Option<Vec<Op>> {
    let bx = p.bx.as_ref()?;
    (w.h_offset, w.v_offset) = p.offsets;
    w.page_size = p.size;
    let fonts = |f: u32| crate::assemble::font_def_of(defs, f);
    let mut wh = |h: u32, _leaders: bool| p.specials.get(h as usize).cloned().flatten();
    let out = origins.map(|_| {
        let (r, out) = crate::origins::Recorder::new();
        w.set_tap(Some(Box::new(r)));
        out
    });
    let r = w.ship_out(bx, p.counts, &fonts, &mut wh);
    drop(w.set_tap(None));
    if let (Some(inst), Some(g)) = (origins, out.and_then(|o| o.locked().take())) {
        crate::origins::keep(inst, p.id, g);
        if let Some(ps) = &p.pieces {
            crate::origins::keep_pieces(inst, p.id, ps);
        }
    }
    let ops = w.take_ops();
    r.ok().map(|()| ops)
}

/// A page's operations but its fonts' definitions (which the page
/// writing a font first has: where it is first written, not what).
fn neutral(ops: &[Op]) -> impl Iterator<Item = &Op> {
    ops.iter()
        .filter(|o| !matches!(o, Op::FontDef { .. } | Op::NativeFontDef { .. }))
}

/// The exact file's link, a fold over one xdvipdfmx session: what the
/// file holds and what a later link goes on from.
struct Base {
    /// The pages, by value.
    ids: Vec<u64>,
    walks: Vec<Arc<Walk>>,
    /// Each page's operations (none: not shipped).
    ops: Vec<Option<Arc<[Op]>>>,
    /// Each page's specials on the document ([`Docs`]).
    docs: Vec<Arc<Docs>>,
    /// [`PageState`] before each page, and after the last.
    states: Vec<PageState>,
    /// Before some pages: the session and the walk's writer.
    snaps: Vec<Arc<Snap>>,
    /// The label xdvipdfmx would give next before each page, and after
    /// the last.
    labels: Vec<u32>,
    /// The glyphs each page marked used ([`Session::take_usage`]).
    usage: Vec<Arc<[u64]>>,
    /// Each page's bytes (empty: a page not shipped).
    chunks: Vec<Arc<[u8]>>,
    /// The session and the writer after the last page, before the end:
    /// where a page is written again ([`Session::reship`]).
    post: Arc<Snap>,
    /// The file's `/Size`.
    size: u32,
    layout: phitex_pdf::Layout,
    /// The end's fonts, colours and resources as written, for a live
    /// file whose pages left them the same ([`Session::finish_replaying`]).
    end: Arc<EndRec>,
}

impl Base {
    /// The latest state kept before one of the first `same` pages, or
    /// after them, that is before one of `n`.
    fn resume(&self, same: usize, n: usize) -> Option<&Arc<Snap>> {
        let mut xs = self.snaps.iter().rev();
        xs.find(|x| x.at <= same && x.at < n)
    }

    /// The file and its pages, where they are the pages `ids`.
    fn whole(&self, ids: &[u64]) -> Option<(phitex_pdf::Layout, Vec<Arc<Walk>>)> {
        (self.ids == ids).then(|| (self.layout.clone(), self.walks.clone()))
    }

    /// The page a fold of the pages `ids` begins at from here.
    fn begins(&self, ids: &[u64]) -> usize {
        let same = same_pages(&self.ids, ids);
        self.resume(same, ids.len()).map_or(0, |x| x.at)
    }

    /// The state kept before page `i`, or after the last.
    fn snap_at(&self, i: usize) -> Option<&Snap> {
        if i == self.ids.len() {
            return Some(&self.post);
        }
        let k = self.snaps.binary_search_by_key(&i, |x| x.at).ok()?;
        Some(&self.snaps[k])
    }
}

/// The link's state before page `at`: xdvipdfmx's session and the walk's
/// writer, as a fold went; and the [`Graft`]s that make it the state of
/// the folds since that went another way to a page before it and came
/// back to the same state ([`Session::converged`]), in order.
struct Snap {
    at: usize,
    s: Arc<Session>,
    w: DviWriter,
    grafts: Vec<Arc<Graft>>,
}

/// The most grafts a [`Snap`] keeps; past them its session is made anew.
const GRAFTS: usize = 16;

impl Snap {
    /// A session as the snapshot stands for (one to go on from).
    fn session(&self) -> Session {
        let mut s = self.s.snapshot();
        for g in &self.grafts {
            s.graft(g);
        }
        s
    }

    /// This state as a fold that went another way came back to it: `g`
    /// after the grafts it has.
    fn grafted(&self, g: &Arc<Graft>) -> Snap {
        let mut grafts = self.grafts.clone();
        grafts.push(g.clone());
        if grafts.len() > GRAFTS {
            let mut s = self.s.snapshot();
            for g in &grafts {
                s.graft(g);
            }
            return Snap {
                at: self.at,
                s: Arc::new(s),
                w: self.w.clone(),
                grafts: Vec::new(),
            };
        }
        Snap {
            at: self.at,
            s: self.s.clone(),
            w: self.w.clone(),
            grafts,
        }
    }
}

/// The link's state between builds.
struct Memo {
    head: Head,
    /// The session as [`Session::direct`] left it (the options, the
    /// config file and the font maps read), kept for a link from the
    /// first page.
    start: Arc<Mutex<Session>>,
    /// The files' questions since `start` was made.
    log: Log,
    /// The exact file's link.
    base: Option<Arc<Mutex<Base>>>,
    /// The last link: its pages and its file (the base's, or a live
    /// one).
    last: Option<(Vec<u64>, Vec<Arc<Walk>>, phitex_pdf::Layout)>,
}

fn memo() -> &'static Mutex<Option<Memo>> {
    static M: std::sync::OnceLock<Mutex<Option<Memo>>> = std::sync::OnceLock::new();
    M.get_or_init(|| Mutex::new(None))
}

/// The link's start being made ([`warm`]).
fn warming() -> &'static Mutex<Option<crate::exec::Beside<()>>> {
    static M: std::sync::OnceLock<Mutex<Option<crate::exec::Beside<()>>>> =
        std::sync::OnceLock::new();
    M.get_or_init(|| Mutex::new(None))
}

/// The state every link of the job starts from (its options, the config file
/// and the font maps read: 30 ms, nothing of the document's) made now, on a
/// thread of its own, as a link's that has linked no page: the first link
/// takes it as it takes the last one's, where the head it finds is the one
/// foretold here and every file the start read is what it was ([`still`]).
/// None is made where a link of this process left its own.
pub(crate) fn warm(p: &XdvPdf, inst: u64, mag: i32, comment: String) {
    if memo().locked().is_some() {
        return;
    }
    let p = p.clone();
    let made = crate::exec::thread(move || {
        let log = Log::default();
        let files: Arc<dyn Files> = Arc::new(Logged {
            files: (p.files)(),
            log: log.clone(),
        });
        let dvi_mag = u32::try_from(mag).unwrap_or(0);
        // (an error is the link's to say, when it meets it)
        let Ok(mut s) = Session::direct(options(&p), files, deflate(), dvi_mag, comment.as_bytes())
        else {
            return;
        };
        s.set_batch_deflate(batch());
        let mut slot = memo().locked();
        if slot.is_none() {
            *slot = Some(Memo {
                head: Head {
                    inst,
                    mag,
                    comment,
                    name: p.name.clone(),
                    date: p.date,
                },
                start: Arc::new(Mutex::new(s)),
                log,
                base: None,
                last: None,
            });
        }
    });
    // (one not waited for before, a build that linked nothing, goes on alone:
    // what it makes is checked as any)
    *warming().locked() = Some(made);
}

/// The most states the link keeps (one before every page of a shorter
/// document): a state holds the session's objects so far, so keeping one
/// before each of many pages would cost the square of their number.
const SNAPS: usize = 32;

/// xdvipdfmx's options for `p`: `xdvipdfmx -q -E -o NAME`, dated.
fn options(p: &XdvPdf) -> DpxOptions {
    DpxOptions {
        pdf_filename: Some(p.name.as_bytes().to_vec()),
        // (in UTC, as with `SOURCE_DATE_EPOCH`; else the time and its zone)
        source_date_epoch: (p.date.1 == 0).then_some(p.date.0),
        now: p.date.0 - 60 * i64::from(p.date.1),
        utc_offset_min: p.date.1,
        ..DpxOptions::default()
    }
}

/// Streams compressed, by level and bytes: a link's end compresses the
/// fonts' and object streams' bytes the last link's did, mostly the
/// same, and finds them here. An entry neither the link nor the one
/// before it used is dropped ([`packed_next`]).
#[derive(Default)]
struct Packed {
    link: u64,
    map: crate::FxHashMap<u64, Vec<PackedOne>>,
    /// This link's streams found, and compressed: their number and bytes.
    found: (usize, usize),
    made: (usize, usize),
}

/// A stream's level, bytes and bytes compressed, and the last link that
/// used them.
type PackedOne = (i32, Arc<[u8]>, Arc<[u8]>, u64);

thread_local! {
    /// A live file's end compressing ([`live`]): a stream compressed at
    /// any level will do; one compressed here is kept at its own level
    /// (the fast one), which an exact file's link never takes, and the
    /// next live link finds it (an edit's end compresses the last one's
    /// object streams, mostly the same).
    static PACK_ANY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn packed() -> &'static Mutex<Packed> {
    static P: std::sync::OnceLock<Mutex<Packed>> = std::sync::OnceLock::new();
    P.get_or_init(Mutex::default)
}

/// The streams the memo keeps: smaller ones are compressed again.
const PACKED_MIN: usize = 4096;

/// A live link's ([`PACK_ANY`]): its end's object streams are small, each
/// a few hundred objects, and compressed at every edit.
const PACKED_MIN_LIVE: usize = 256;

fn packed_min() -> usize {
    if PACK_ANY.with(std::cell::Cell::get) {
        PACKED_MIN_LIVE
    } else {
        PACKED_MIN
    }
}

/// A link that compresses streams begins: what the last two did not use
/// is dropped.
fn packed_next() {
    let mut p = packed().locked();
    p.link += 1;
    p.found = (0, 0);
    p.made = (0, 0);
    let keep = p.link.saturating_sub(1);
    p.map.retain(|_, v| {
        v.retain(|e| e.3 >= keep);
        !v.is_empty()
    });
}

/// `data` compressed at `level`, from the memo if it has it.
fn packed_get(level: i32, data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < packed_min() {
        return None;
    }
    let h = phitex_defuse::hash_bytes(0, data);
    let any = PACK_ANY.with(std::cell::Cell::get);
    let mut p = packed().locked();
    let link = p.link;
    let v = p.map.get_mut(&h)?;
    let e = v
        .iter_mut()
        .find(|e| (any || e.0 == level) && *e.1 == *data)?;
    e.3 = link;
    let out = e.2.to_vec();
    p.found.0 += 1;
    p.found.1 += data.len();
    Some(out)
}

fn packed_put(level: i32, data: &[u8], out: &[u8]) {
    let mut p = packed().locked();
    p.made.0 += 1;
    p.made.1 += data.len();
    if data.len() < packed_min() {
        return;
    }
    let h = phitex_defuse::hash_bytes(0, data);
    let link = p.link;
    let v = p.map.entry(h).or_default();
    // (compressed on two threads at once, [`Ahead`])
    if !v.iter().any(|e| e.0 == level && *e.1 == *data) {
        v.push((level, Arc::from(data), Arc::from(out), link));
    }
}

/// zlib's `compress2`, as xdvipdfmx links it.
fn deflate() -> phitex_xdvipdfmx::obj::Deflate {
    Box::new(|level, data| {
        packed_get(level, data).unwrap_or_else(|| {
            let out = phitex_codecs::deflate::compress(data, level);
            packed_put(level, data, &out);
            out
        })
    })
}

/// The end's streams compressed on the engine's threads (those the memo
/// has not).
fn batch() -> phitex_xdvipdfmx::obj::BatchDeflate {
    Box::new(|jobs: &[(i32, &[u8])]| {
        let mut out: Vec<Option<Vec<u8>>> = jobs.iter().map(|j| packed_get(j.0, j.1)).collect();
        let miss: Vec<usize> = (0..jobs.len()).filter(|&i| out[i].is_none()).collect();
        let mut ex = crate::exec::Inner(crate::exec::threads(None));
        let made = crate::exec::map_on(&mut ex, miss.len(), &|k| {
            let (level, data) = jobs[miss[k]];
            phitex_codecs::deflate::compress(data, level)
        });
        for (k, m) in made.into_iter().enumerate() {
            let (level, data) = jobs[miss[k]];
            packed_put(level, data, &m);
            out[miss[k]] = Some(m);
        }
        out.into_iter().map(Option::unwrap_or_default).collect()
    })
}

/// A fatal error of xdvipdfmx's, as it says it (`xdvipdfmx:fatal: ...`).
fn fatal(e: &phitex_xdvipdfmx::ctx::Fatal) -> String {
    e.to_string()
}

/// What a fold takes beyond the pages.
struct Fold<'a> {
    start: &'a Mutex<Session>,
    base: Option<&'a Base>,
    files: Arc<dyn Files>,
    mag: i32,
    comment: &'a str,
    defs: &'a Defs,
    origins: Option<u64>,
    /// The threads the changed pages are made ready on ([`Ahead`]).
    threads: usize,
}

/// What other threads make ready of the pages that changed while the fold
/// writes the pages before them: one walks them in order from the fold's
/// own writer and tells their specials on the document
/// ([`Ahead::walk_on`]); the others compress their streams, in the memo
/// ([`packed_put`]), by writing each page on the base's session before it.
/// The fold takes the operations where its own writer is what they were
/// walked from, and a stream where its bytes are the same; what is not
/// ready, or made from another state, it makes itself.
struct Ahead {
    /// The fold's page now: one it has come to is made ready no more.
    now: std::sync::atomic::AtomicUsize,
    pages: Vec<AheadPage>,
}

#[derive(Default)]
struct AheadPage {
    walked: std::sync::OnceLock<Walked>,
    docs: std::sync::OnceLock<Arc<Docs>>,
}

/// A page's operations, the writer they were walked from and the writer
/// after them.
struct Walked {
    from: DviWriter,
    ops: Option<Arc<[Op]>>,
    after: DviWriter,
}

impl Ahead {
    /// The pages from the fold's on walked one after another from its
    /// writer `w`, and their specials told ([`Docs`]): the fold's own
    /// walks, on another thread. A page
    /// the base has walked from the same writer is passed over, and the
    /// walks end where it keeps no writer to go on from.
    fn walk_on(
        &self,
        f: &Fold<'_>,
        ids: &[u64],
        walks: &[Arc<Walk>],
        from: usize,
        mut w: DviWriter,
    ) {
        let mut s = f.start.locked().snapshot();
        for i in from..walks.len() {
            // (the fold done, or gone on past here: its own pages first)
            let now = self.now.load(std::sync::atomic::Ordering::Relaxed);
            if now == usize::MAX {
                return;
            }
            let was = f.base.and_then(|b| {
                let same = b.ids.get(i) == Some(&ids[i]) && w.same_ahead(&b.snap_at(i)?.w);
                same.then(|| b.snap_at(i + 1).map(|x| x.w.clone()))
            });
            match was {
                Some(Some(after)) => {
                    w = after;
                    continue;
                }
                Some(None) => return,
                None => {}
            }
            let start = w.clone();
            let ops = walk(&mut w, &walks[i], f.defs, f.origins).map(Arc::<[Op]>::from);
            let docs = Docs::of(ops.as_deref(), i, &mut s);
            let _ = self.pages[i].docs.set(Arc::new(docs));
            let _ = self.pages[i].walked.set(Walked {
                from: start,
                ops,
                after: w.clone(),
            });
        }
    }

    /// Page `i`'s streams compressed, once walked.
    fn write(&self, b: &Base, files: &Arc<dyn Files>, i: usize) {
        let Some(ops) = self.pages[i].walked.get().and_then(|x| x.ops.as_ref()) else {
            return;
        };
        let Some(x) = b.snap_at(i) else { return };
        let mut s = x.session();
        s.set_files(files.clone());
        // (its bytes and any error are the fold's own to make)
        if s.state_before(ops).is_ok() {
            let _ = s.page_ops(ops);
        }
    }
}

/// [`fold_on`], the changed pages made ready ahead of it on `f.threads`
/// threads ([`Ahead`]).
fn fold(
    f: &Fold<'_>,
    ids: &[u64],
    walks: &[Arc<Walk>],
    converge: bool,
    from: Option<Going>,
) -> Result<(Base, Times), String> {
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    let whole = |x: (Folded, Times)| match x {
        (Folded::Whole(b), t) => Ok((b, t)),
        (Folded::Part(g), _) => Err(format!("the fold stopped before page {}", g.i + 1)),
    };
    let from = from.unwrap_or_else(|| Going::new(f, ids));
    let begin = from.i;
    let kept = |i: usize| f.base.is_some_and(|b| b.ids.get(i) == Some(&ids[i]));
    let changed: Vec<usize> = (begin..walks.len()).filter(|&i| !kept(i)).collect();
    // (the first is the fold's own, at once)
    let n = f.threads.saturating_sub(1).min(changed.len());
    if n == 0 || changed.len() < 2 || cfg!(target_arch = "wasm32") {
        return fold_on(f, ids, walks, converge, None, Some(from), &|_| false).and_then(whole);
    }
    let ahead = Ahead {
        now: AtomicUsize::new(begin),
        pages: walks.iter().map(|_| AheadPage::default()).collect(),
    };
    let w = from.w.clone();
    // (one walks them, faster than they are written, and tells their
    // specials; the others compress their streams)
    let walker = || ahead.walk_on(f, ids, walks, begin, w);
    let next = AtomicUsize::new(1);
    let writer = || {
        let Some(b) = f.base else { return };
        while let Some(&i) = changed.get(next.fetch_add(1, Relaxed)) {
            while ahead.pages[i].walked.get().is_none() && ahead.now.load(Relaxed) < i {
                std::thread::sleep(std::time::Duration::from_micros(50));
            }
            if ahead.now.load(Relaxed) < i {
                ahead.write(b, &f.files, i);
            }
        }
    };
    std::thread::scope(|sc| {
        // (one not started: the fold makes every page itself)
        let thread = || {
            std::thread::Builder::new()
                .name("phitex-worker".to_owned())
                .stack_size(phitex_defuse::WORKER_STACK)
        };
        let _ = thread().spawn_scoped(sc, walker);
        for _ in 1..n {
            let _ = thread().spawn_scoped(sc, writer);
        }
        let r = fold_on(f, ids, walks, converge, Some(&ahead), Some(from), &|_| {
            false
        });
        ahead.now.store(usize::MAX, Relaxed);
        r.and_then(whole)
    })
}

/// The fold's times: the walk, xdvipdfmx's pages, the snapshots, the
/// end; and the page it began at.
#[derive(Default)]
struct Times {
    from: usize,
    /// The page from which the base's pages were kept (none: folded to
    /// the end), the pages folded, whether the end was replayed.
    to: Option<usize>,
    done: usize,
    replayed: bool,
    checks: usize,
    /// The base's pages kept between pages folded.
    kept: usize,
    converge: std::time::Duration,
    start: std::time::Duration,
    layout: std::time::Duration,
    walk: std::time::Duration,
    pages: std::time::Duration,
    snaps: std::time::Duration,
    end: std::time::Duration,
}

/// A fold under way ([`fold_on`]) before its page `i`: what it has of the
/// pages before, xdvipdfmx's session and the walk's writer there. What
/// [`ahead`] leaves and a fold goes on from.
struct Going {
    i: usize,
    s: Session,
    w: DviWriter,
    ids: Vec<u64>,
    walks: Vec<Arc<Walk>>,
    ops: Vec<Option<Arc<[Op]>>>,
    docs: Vec<Arc<Docs>>,
    states: Vec<PageState>,
    snaps: Vec<Arc<Snap>>,
    labels: Vec<u32>,
    usage: Vec<Arc<[u64]>>,
    chunks: Vec<Arc<[u8]>>,
    /// The page the fold went on from last: the one it began at, or one
    /// after a stretch of the base's pages kept.
    seg: usize,
    /// A state kept from the base, grafted, the fold goes on from: pushed
    /// as the snapshot before its page.
    kept_snap: Option<Arc<Snap>>,
}

impl Going {
    /// Before the first page: a session begun, or from the state `b` kept
    /// before the first page whose identity is not `ids`' (the latest kept
    /// at or before it).
    fn new(f: &Fold<'_>, ids: &[u64]) -> Going {
        let same = f.base.map_or(0, |b| same_pages(&b.ids, ids));
        let resume = f.base.and_then(|b| Some((b, b.resume(same, ids.len())?)));
        match resume {
            Some((b, r)) => {
                let k = r.at;
                Going {
                    i: k,
                    s: r.session(),
                    w: r.w.clone(),
                    ids: b.ids[..k].to_vec(),
                    walks: b.walks[..k].to_vec(),
                    ops: b.ops[..k].to_vec(),
                    docs: b.docs[..k].to_vec(),
                    states: b.states[..k].to_vec(),
                    snaps: b.snaps.iter().filter(|x| x.at < k).cloned().collect(),
                    labels: b.labels[..k].to_vec(),
                    usage: b.usage[..k].to_vec(),
                    chunks: b.chunks[..k].to_vec(),
                    seg: k,
                    kept_snap: Some(r.clone()),
                }
            }
            None => Going {
                i: 0,
                s: f.start.locked().snapshot(),
                w: DviWriter::new_xdv_ops(f.mag, f.comment),
                ids: Vec::new(),
                walks: Vec::new(),
                ops: Vec::new(),
                docs: Vec::new(),
                states: Vec::new(),
                snaps: Vec::new(),
                labels: Vec::new(),
                usage: Vec::new(),
                chunks: Vec::new(),
                seg: 0,
                kept_snap: None,
            },
        }
    }

    /// This fold gone back to where it can go on as one of the pages `ids`:
    /// as it stands where its pages are their first, else at the latest
    /// state it kept before the first that is not; none kept: not at all.
    fn on(mut self, ids: &[u64]) -> Option<Going> {
        let same = same_pages(&self.ids, ids);
        if same == self.i {
            return Some(self);
        }
        let r = self.snaps.iter().rev().find(|x| x.at <= same)?.clone();
        let k = r.at;
        self.snaps.retain(|x| x.at < k);
        self.ids.truncate(k);
        self.walks.truncate(k);
        self.ops.truncate(k);
        self.docs.truncate(k);
        self.states.truncate(k);
        self.labels.truncate(k);
        self.usage.truncate(k);
        self.chunks.truncate(k);
        (self.i, self.seg) = (k, k);
        self.s = r.session();
        self.w = r.w.clone();
        self.kept_snap = Some(r);
        Some(self)
    }
}

/// How many pages `a` and `b` begin with that are the same.
fn same_pages(a: &[u64], b: &[u64]) -> usize {
    a.iter().zip(b).take_while(|(x, y)| x == y).count()
}

/// Where [`fold_on`] ended.
#[allow(clippy::large_enum_variant)]
enum Folded {
    Whole(Base),
    /// Stopped as asked, before the page it says.
    Part(Going),
}

/// The exact file of `walks` (the pages, `ids` their identities): a fold
/// over one xdvipdfmx session, from the state the base kept before the
/// first page that differs from its (the pages before it keep their
/// bytes, a page whose bytes are the base's its chunk), up to a page
/// where the base's pages go on and the state is the base's there but
/// for where it stands (`converge`, [`Session::converged`]): the pages
/// from there are the base's, each object as far further as the pages
/// before it grew, and the end is written from the base's last state
/// with that graft ([`Session::graft`]). A letter typed on one page
/// writes that page and the end, not every page after it.
///
/// It goes on from `from`, a fold of the same pages up to its page
/// ([`Going::on`]), or begins ([`Going::new`]); and stops before a page
/// `until` says.
#[allow(clippy::too_many_lines)]
fn fold_on(
    f: &Fold<'_>,
    ids: &[u64],
    walks: &[Arc<Walk>],
    converge: bool,
    ahead: Option<&Ahead>,
    from: Option<Going>,
    until: &dyn Fn(usize) -> bool,
) -> Result<(Folded, Times), String> {
    let t_fold = std::time::Instant::now();
    let n = walks.len();
    let Going {
        mut i,
        mut s,
        mut w,
        ids: _,
        walks: _,
        mut ops,
        mut docs,
        mut states,
        mut snaps,
        mut labels,
        mut usage,
        mut chunks,
        mut seg,
        mut kept_snap,
    } = from.unwrap_or_else(|| Going::new(f, ids));
    s.set_files(f.files.clone());
    s.record_usage(true);
    let mut t = Times {
        from: i,
        ..Times::default()
    };
    let old = f.base.map_or(&[][..], |b| &b.chunks[..]);
    t.start = t_fold.elapsed();
    let every = n.div_ceil(SNAPS).max(1);
    let mut grafted: Option<(usize, Arc<Graft>)> = None;
    while i < n {
        let p = &walks[i];
        // (asked past the check below that the base's pages go on here)
        let stop = until(i);
        if let Some(a) = ahead {
            a.now.store(i, std::sync::atomic::Ordering::Relaxed);
        }
        // (the base's pages from here, and its state here but for where it
        // stands: they and its end, the graft applied; or, where pages
        // after differ again, its pages up to a state kept before the next
        // that differs, the fold going on from that state grafted)
        if converge
            && i > seg
            && let Some(b) = f.base
            && b.ids.len() == n
            && b.ids[i] == ids[i]
            && b.labels.get(i) == Some(&s.next_label())
            && let Some(x) = b.snaps.iter().find(|x| x.at == i)
            && w.same_ahead(&x.w)
        {
            let t0 = std::time::Instant::now();
            let g = s.converged(&x.s, &x.grafts, &b.post.s, &b.post.grafts);
            t.converge += t0.elapsed();
            if crate::exec::prof_flag!("PHITEX_TEX_TIME") && t.checks == 0 {
                let c = std::time::Instant::now();
                let clock = || u64::try_from(c.elapsed().as_micros()).unwrap_or(u64::MAX);
                let parts: Vec<String> = s
                    .compare_timed(&x.s, &clock)
                    .into_iter()
                    .filter(|p| p.1 >= 50)
                    .map(|(w, us)| format!("{w} {us} µs"))
                    .collect();
                eprintln!(
                    "xdv pdf: the state compared before page {}: {}",
                    i + 1,
                    parts.join(", ")
                );
            }
            t.checks += 1;
            if let Some(g) = g {
                let g = Arc::new(g.with_after(b.usage[i..].to_vec()));
                // (the next page that differs, and the last state the base
                // kept at or before it, past this one)
                let next = (i..n).find(|&j| b.ids[j] != ids[j]);
                let back = next.and_then(|j| b.snaps.iter().rev().find(|x| x.at <= j && x.at > i));
                if next.is_none() {
                    grafted = Some((i, g));
                    break;
                }
                // (none kept between: the fold goes on through them)
                if let Some(back) = back {
                    let m = back.at;
                    chunks.extend(b.chunks[i..m].iter().cloned());
                    ops.extend(b.ops[i..m].iter().cloned());
                    docs.extend(b.docs[i..m].iter().cloned());
                    states.extend(b.states[i..m].iter().cloned());
                    labels.extend(b.labels[i..m].iter().copied());
                    usage.extend(b.usage[i..m].iter().cloned());
                    snaps.extend(
                        b.snaps
                            .iter()
                            .filter(|x| x.at >= i && x.at < m)
                            .map(|x| Arc::new(x.grafted(&g))),
                    );
                    let there = Arc::new(back.grafted(&g));
                    s = there.session();
                    s.set_files(f.files.clone());
                    s.record_usage(true);
                    w = there.w.clone();
                    kept_snap = Some(there);
                    t.kept += m - i;
                    seg = m;
                    i = m;
                    continue;
                }
            }
            if crate::exec::prof_flag!("PHITEX_TEX_TIME") {
                eprintln!(
                    "xdv pdf: not the base's state before page {}: {}",
                    i + 1,
                    s.differs(&x.s)
                );
                if crate::exec::obs_flag!("PHITEX_XDV_STATE") {
                    let d = s.moved_objects(&x.s, &b.post.s);
                    eprintln!("xdv pdf: {} objects moved", d.len());
                    d.iter().take(6).for_each(|x| eprintln!("  {x}"));
                }
            }
        }
        if stop {
            return Ok((
                Folded::Part(Going {
                    i,
                    s,
                    w,
                    ids: ids[..i].to_vec(),
                    walks: walks[..i].to_vec(),
                    ops,
                    docs,
                    states,
                    snaps,
                    labels,
                    usage,
                    chunks,
                    seg,
                    kept_snap,
                }),
                t,
            ));
        }
        if i == seg
            && let Some(r) = kept_snap.take()
        {
            // (the state gone on from: the base's, kept as it is)
            snaps.push(r);
        } else if i.is_multiple_of(every) {
            let t0 = std::time::Instant::now();
            snaps.push(Arc::new(Snap {
                at: i,
                s: Arc::new(s.snapshot()),
                w: w.clone(),
                grafts: Vec::new(),
            }));
            t.snaps += t0.elapsed();
        }
        labels.push(s.next_label());
        let t0 = std::time::Instant::now();
        // (the base's page walked from the same writer: its operations and
        // its specials on the document; a changed one walked ahead from it)
        let was = f.base.and_then(|b| {
            let x = b.snap_at(i)?;
            let after = b.snap_at(i + 1)?;
            (b.ids.get(i) == Some(&ids[i]) && w.same_ahead(&x.w)).then(|| (b, after.w.clone()))
        });
        let made = ahead.and_then(|a| a.pages.get(i));
        let mut known: Option<Arc<Docs>> = None;
        let o: Option<Arc<[Op]>> = if let Some((b, after)) = was {
            w = after;
            known = Some(b.docs[i].clone());
            b.ops[i].clone()
        } else if let Some(x) = made
            .and_then(|a| a.walked.get())
            .filter(|x| w.same_ahead(&x.from))
        {
            w = x.after.clone();
            known = made.and_then(|a| a.docs.get()).cloned();
            x.ops.clone()
        } else {
            walk(&mut w, p, f.defs, f.origins).map(Arc::<[Op]>::from)
        };
        t.walk += t0.elapsed();
        let st = match &o {
            Some(o) => s.state_before(o),
            None => s.page_state(),
        };
        states.push(st.map_err(|e| fatal(&e))?);
        let t0 = std::time::Instant::now();
        let bytes: Arc<[u8]> = match &o {
            Some(o) => Arc::from(s.page_ops(o).map_err(|e| fatal(&e))?.pdf),
            None => Arc::from(&[][..]),
        };
        t.pages += t0.elapsed();
        t.done += 1;
        usage.push(Arc::from(s.take_usage()));
        // (a page whose bytes are the last file's: that file's bytes, the
        // same allocation, so that an update finds them unchanged at once)
        match old.get(i) {
            Some(x) if **x == *bytes => chunks.push(x.clone()),
            _ => chunks.push(bytes),
        }
        docs.push(known.unwrap_or_else(|| Arc::new(Docs::of(o.as_deref(), i, &mut s))));
        ops.push(o);
        i += 1;
    }
    let t0 = std::time::Instant::now();
    let (post, mut s, rec) = if let (Some((i, g)), Some(b)) = (&grafted, f.base) {
        {
            let i = *i;
            t.to = Some(i);
            chunks.extend(b.chunks[i..].iter().cloned());
            ops.extend(b.ops[i..].iter().cloned());
            docs.extend(b.docs[i..].iter().cloned());
            states.extend(b.states[i..].iter().cloned());
            labels.extend(b.labels[i..].iter().copied());
            usage.extend(b.usage[i..].iter().cloned());
            snaps.extend(
                b.snaps
                    .iter()
                    .filter(|x| x.at >= i)
                    .map(|x| Arc::new(x.grafted(g))),
            );
            let post = Arc::new(b.post.grafted(g));
            let mut s = post.session();
            s.set_files(f.files.clone());
            (post, s, Some(b.end.clone()))
        }
    } else {
        {
            states.push(s.page_state().map_err(|e| fatal(&e))?);
            labels.push(s.next_label());
            let post = Arc::new(Snap {
                at: n,
                s: Arc::new(s.snapshot()),
                w: w.clone(),
                grafts: Vec::new(),
            });
            (post, s, f.base.map(|b| b.end.clone()))
        }
    };
    t.snaps += t0.elapsed();
    let t0 = std::time::Instant::now();
    let (tail, end) = if let Some(r) = &rec {
        let (tail, new) = s.finish_again(r).map_err(|e| fatal(&e))?;
        t.replayed = new.is_none();
        (tail, new.map_or_else(|| r.clone(), Arc::new))
    } else {
        let (tail, end) = s.finish_recorded().map_err(|e| fatal(&e))?;
        (tail, Arc::new(end))
    };
    t.end = t0.elapsed();
    let t0 = std::time::Instant::now();
    let layout = layout(&chunks, &tail, &s)
        .ok_or("xdvipdfmx: the file's cross-reference section was not written")?;
    t.layout = t0.elapsed();
    Ok((
        Folded::Whole(Base {
            ids: ids.to_vec(),
            walks: walks.to_vec(),
            ops,
            docs,
            states,
            snaps,
            labels,
            usage,
            chunks,
            post,
            size: s.next_label(),
            layout,
            end,
        }),
        t,
    ))
}

/// A special on the document: the page it names, if it names one; its
/// bytes.
type DocSpecial = (Option<usize>, Vec<u8>);

/// A page's specials on the document, which a page written again does
/// not do again ([`Again::Skip`], [`Again::Outline`]): the document's,
/// in page order, are the file's, or the outline is made anew. One that
/// names its page (`@thispage`, `@xpos`, ...) is that page's.
#[derive(Clone, Default, PartialEq, Eq)]
struct Docs {
    skip: Vec<DocSpecial>,
    outline: Vec<DocSpecial>,
    /// One that can't be done again ([`Again::Never`]): its start.
    never: Option<String>,
    /// The names of the forms the page makes (`pdf:bxobj @name`): a page
    /// written again makes its forms again under the names the file has
    /// them by, which is the document's file where each name is made
    /// once and the file's names are among the document's ([`live`]).
    forms: Vec<Vec<u8>>,
}

impl Docs {
    fn of(ops: Option<&[Op]>, page: usize, s: &mut Session) -> Docs {
        let mut d = Docs::default();
        for o in ops.unwrap_or_default() {
            let Op::Special(x) = o else { continue };
            let keys = [
                &b"@thispage"[..],
                b"@prevpage",
                b"@nextpage",
                b"@xpos",
                b"@ypos",
                b"@page",
            ];
            // (a picture's page has some thousands of specials, few with an
            // `@`; the two searches as they were took as long as writing
            // the page)
            let ats = x.iter().enumerate().filter(|&(_, &c)| c == b'@');
            let bound = (x.contains(&b'@')
                && ats
                    .into_iter()
                    .any(|(i, _)| keys.iter().any(|k| x[i..].starts_with(k))))
            .then_some(page);
            let four = |k: &[u8; 4]| {
                let k = u32::from_be_bytes(*k);
                let mut w = 0u32;
                x.iter().any(|&c| {
                    w = w << 8 | u32::from(c);
                    w == k
                })
            };
            if ((x.contains(&b'j') && four(b"xobj")) || (x.contains(&b'm') && four(b"form")))
                && let Ok(Some(f)) = s.form_defined(x)
            {
                d.forms.push(f);
            }
            match s.again(x) {
                Ok(Again::Do) => {}
                Ok(Again::Skip) => d.skip.push((bound, x.clone())),
                Ok(Again::Outline) => d.outline.push((bound, x.clone())),
                Ok(Again::Never) | Err(_) => {
                    d.never.get_or_insert_with(|| {
                        String::from_utf8_lossy(&x[..x.len().min(48)]).into_owned()
                    });
                }
            }
        }
        d
    }
}

/// The names of the forms the pages of `ds` make ([`Docs::forms`]), none
/// if one is made twice.
fn forms(ds: &[Arc<Docs>]) -> Option<std::collections::BTreeSet<&[u8]>> {
    let mut all = std::collections::BTreeSet::new();
    ds.iter()
        .flat_map(|d| d.forms.iter())
        .all(|f| all.insert(f.as_slice()))
        .then_some(all)
}

/// The live file of `walks` from base `b` ([`phitex_pdf::Layout::live`]):
/// the pages whose operations differ from the base's, and the pages past
/// its last, written again after its last page ([`Session::reship`]),
/// the pages past the document's last dropped, the outline made anew if
/// it changed, the end written again, the rest of the base's file kept,
/// so that an update section holds those pages, what the end changed,
/// and nothing else. Not where a page can't be written again so (a
/// special that can't be done again, the document's specials on the
/// document not the file's, a page given or leaving another state than
/// the page before it left or the page after it found, [`PageState`]):
/// the exact file's link then. The pages written again, the file and the
/// link's times; or why not.
#[allow(clippy::too_many_lines)]
fn live(
    b: &Base,
    walks: &[Arc<Walk>],
    files: Arc<dyn Files>,
    defs: &Defs,
    origins: Option<u64>,
) -> Result<(usize, phitex_pdf::Layout, String), String> {
    let (n, bn) = (walks.len(), b.ids.len());
    let t0 = std::time::Instant::now();
    let mut s = b.post.session();
    s.set_files(files);
    let t_snap = t0.elapsed();
    if crate::exec::prof_flag!("PHITEX_TEX_TIME") {
        let c = std::time::Instant::now();
        let clock = || u64::try_from(c.elapsed().as_micros()).unwrap_or(u64::MAX);
        let parts: Vec<String> = s
            .clone_timed(&clock)
            .into_iter()
            .filter(|p| p.1 >= 100)
            .map(|(w, us)| format!("{w} {us} µs"))
            .collect();
        eprintln!(
            "xdv pdf: live: the session's copy by part ({} grafts): {}",
            b.post.grafts.len(),
            parts.join(", ")
        );
    }
    let mut w = b.post.w.clone();
    // (each page's operations and specials on the document; the pages to
    // write again)
    let mut again: Vec<(usize, Vec<Op>)> = Vec::new();
    let mut docs: Vec<Arc<Docs>> = Vec::with_capacity(n);
    let mut n_walked = 0usize;
    for (i, p) in walks.iter().enumerate() {
        if i < bn && Arc::ptr_eq(p, &b.walks[i]) {
            docs.push(b.docs[i].clone());
            continue;
        }
        n_walked += 1;
        let Some(ops) = walk(&mut w, p, defs, origins) else {
            return Err(format!("page {} is not shipped", i + 1));
        };
        if i < bn
            && let Some(x) = b.ops[i].as_deref()
            && neutral(&ops).eq(neutral(x))
        {
            docs.push(b.docs[i].clone());
            continue;
        }
        let d = Docs::of(Some(&ops), i, &mut s);
        if let Some(x) = &d.never {
            return Err(format!(
                "page {} has a special that can't be done again: {x}",
                i + 1
            ));
        }
        docs.push(Arc::new(d));
        again.push((i, ops));
    }
    let t_walk = t0.elapsed().saturating_sub(t_snap);
    if again.is_empty() && n == bn {
        return Ok((0, b.layout.clone(), String::new()));
    }
    let seq = |ds: &[Arc<Docs>], f: fn(&Docs) -> &Vec<DocSpecial>| {
        ds.iter()
            .flat_map(|d| f(d).iter().cloned())
            .collect::<Vec<_>>()
    };
    if seq(&docs, |d| &d.skip) != seq(&b.docs, |d| &d.skip) {
        return Err("the document's specials on the document changed".to_owned());
    }
    // (each form made once by name, and every name the file has made
    // again or kept: the file's form objects then the document's,
    // written again where a page makes one again)
    match (forms(&docs), forms(&b.docs)) {
        (Some(now), Some(was)) if was.is_subset(&now) => {}
        _ => {
            return Err(
                "a form made twice under one name, or a name the file has no longer made"
                    .to_owned(),
            );
        }
    }
    let (outline, old_outline) = (seq(&docs, |d| &d.outline), seq(&b.docs, |d| &d.outline));
    let outline_again = outline != old_outline;
    if outline_again && outline.iter().chain(&old_outline).any(|x| x.0.is_some()) {
        return Err("the outline changed, an entry naming its page".to_owned());
    }
    let last = &b.states[bn];
    let mut chunk = Vec::new();
    // (what the page before the next one written again left, if it was
    // written again)
    let mut left: Option<(usize, PageState)> = None;
    for (k, (i, ops)) in again.iter().enumerate() {
        let i = *i;
        let given = match &left {
            Some((j, st)) if *j + 1 == i => st.clone(),
            _ => b.states[i.min(bn)].clone(),
        };
        if !given.same_fixed(last) {
            return Err(format!(
                "page {} found another state than the last page left: {}",
                i + 1,
                given.differs(last)
            ));
        }
        s.set_page_state(&given);
        chunk.extend(s.reship(i, ops, b.size).map_err(|e| fatal(&e))?.pdf);
        let now = s.page_state().map_err(|e| fatal(&e))?;
        if !now.same_fixed(last) {
            return Err(format!(
                "page {} left another state than the last page: {}",
                i + 1,
                now.differs(last)
            ));
        }
        // (the page after it, kept, found what it left)
        let next_kept = i + 1 < n && again.get(k + 1).is_none_or(|x| x.0 != i + 1);
        if next_kept && (i + 1 >= bn || now != b.states[i + 1]) {
            return Err(format!(
                "page {} left another state than page {} found",
                i + 1,
                i + 2
            ));
        }
        left = Some((i, now));
    }
    // (the document's last page kept: what it left the end's)
    let last_kept = again.last().is_none_or(|x| x.0 + 1 != n);
    if last_kept && n < bn && !b.states[n].same_fixed(last) {
        return Err(format!(
            "page {n}, now the last, left another state than the last page"
        ));
    }
    s.set_page_state(last);
    if n < bn {
        s.truncate(n);
    }
    if outline_again {
        let specials: Vec<Vec<u8>> = outline.into_iter().map(|x| x.1).collect();
        s.outlines_again(&specials).map_err(|e| fatal(&e))?;
    }
    let t_pages = t0.elapsed().saturating_sub(t_snap + t_walk);
    let t = std::time::Instant::now();
    let clock = || u64::try_from(t.elapsed().as_micros()).unwrap_or(u64::MAX);
    // (the end's streams: those compressed before taken at their level,
    // the others compressed fast; the exact file's are made at its own)
    // (`PHITEX_XDV_REPLAY_CHECK`, observe: the end also written whole,
    // from a copy, and the two compared, both at the exact file's level,
    // the replayed streams' level)
    let mut twin = crate::exec::obs_flag!("PHITEX_XDV_REPLAY_CHECK").then(|| s.snapshot());
    if twin.is_none() {
        s.compress_fast();
    }
    PACK_ANY.with(|c| c.set(true));
    let r = s.finish_replaying(&clock, &b.end);
    let whole = twin.as_mut().map(|x| x.finish_timed(&|| 0));
    PACK_ANY.with(|c| c.set(false));
    let (tail, steps, replayed) = r.map_err(|e| fatal(&e))?;
    if let Some(w) = whole {
        let w = w.map_err(|e| fatal(&e))?.0;
        let at = tail
            .iter()
            .zip(&w)
            .position(|(x, y)| x != y)
            .or((tail.len() != w.len()).then(|| tail.len().min(w.len())));
        eprintln!(
            "xdv pdf: replay check: {} ({} bytes{})",
            match at {
                None => "same".to_owned(),
                Some(k) => format!("DIFFERENT at byte {k} of the end"),
            },
            tail.len(),
            if replayed {
                ", replayed"
            } else {
                ", written whole"
            }
        );
    }
    let t_end = t.elapsed();
    let steps: Vec<String> = steps.iter().map(|(w, us)| format!("{w} {us} µs")).collect();
    let mut chunks = b.chunks.clone();
    chunks.push(Arc::from(chunk));
    let (found, made) = {
        let p = packed().locked();
        (p.found, p.made)
    };
    let times = format!(
        "the session taken {t_snap:?}, {n_walked} pages walked {t_walk:?}, the pages written {t_pages:?}, end {t_end:?} ({}; streams found compressed {} of {} bytes, compressed {} of {} bytes){}{}",
        steps.join(", "),
        found.0,
        found.1,
        made.0,
        made.1,
        if n == bn {
            String::new()
        } else {
            format!(", {bn} pages now {n}")
        },
        if outline_again {
            ", the outline made anew"
        } else {
            ""
        }
    );
    layout(&chunks, &tail, &s)
        .map(|l| (again.len(), l, times))
        .ok_or_else(|| "no cross-reference section".to_owned())
}

/// What the link takes beyond the pages: `p` with the job's date, its
/// [`Head`].
fn inputs(cx: &mut Ctx<'_>, p: &XdvPdf) -> Result<(XdvPdf, Head), Stop> {
    let v = cx.values();
    // (the PDF's date read as the job's binding, `epoch`, where the job
    // has one: a value the link's run reads, so a build whose date moved
    // (a graph loaded in a later process with no `SOURCE_DATE_EPOCH`,
    // docs/spec-persisted-graph.md §3.3) links again, not only one whose
    // `\time` moved)
    let date = crate::assemble::field(cx, EPOCH)?.map_or(p.date, |x| {
        let n = |i| crate::val::int_at(v, x, i);
        (n(0), i32::try_from(n(1)).unwrap_or(0))
    });
    let p = XdvPdf { date, ..p.clone() };
    let comment = crate::assemble::field(cx, "dvicomment")?
        .map(|x| str_of(v, x))
        .unwrap_or_default();
    let mag =
        i32::try_from(crate::assemble::field(cx, "param:mag")?.map_or(1000, |x| int_of(v, x)))
            .unwrap_or(1000);
    let head = Head {
        inst: v.instance(),
        mag,
        comment,
        name: p.name.clone(),
        date: p.date,
    };
    Ok((p, head))
}

/// The exact file's link made ahead of its run ([`ahead`]), on pages as
/// they stood: the run goes on from it as far as its own pages are those.
struct Guess {
    head: Head,
    /// The session it began from: the [`Memo`]'s.
    start: Arc<Mutex<Session>>,
    /// The base it folds against: the memo's, or a whole file it made
    /// itself of pages that have moved since.
    base: Option<Arc<Mutex<Base>>>,
    going: Option<Going>,
}

fn guess() -> &'static Mutex<Option<Guess>> {
    static M: std::sync::OnceLock<Mutex<Option<Guess>>> = std::sync::OnceLock::new();
    M.get_or_init(|| Mutex::new(None))
}

/// The one of `a` and `b` with more of the pages `ids` in their places
/// (`a` where they have as many).
fn nearest(
    a: Option<Arc<Mutex<Base>>>,
    b: Option<Arc<Mutex<Base>>>,
    ids: &[u64],
) -> Option<Arc<Mutex<Base>>> {
    let k = |x: &Arc<Mutex<Base>>| {
        let x = x.locked();
        x.ids.iter().zip(ids).filter(|(a, b)| a == b).count()
    };
    match (a, b) {
        (Some(a), Some(b)) => Some(if k(&b) > k(&a) { b } else { a }),
        (a, b) => a.or(b),
    }
}

/// One page of the exact file's link made ahead of its run
/// (`Operation::ahead`), into the [`Guess`]: the next page that the page
/// layer has behind it ([`Ctx::fold_behind_frontier`]), or, where the
/// base's pages go on from there, the whole file; whether there was one.
/// The pages past the layer's frontier are the last run's, which an edit
/// that changes a page or two leaves as they are. What this reads may
/// still change: a page is its value's content ([`Walk::of`]), so the run
/// takes a page made here only for the same page, after the same pages,
/// with the same head and files.
#[allow(clippy::too_many_lines)]
pub(crate) fn ahead(
    cx: &mut Ctx<'_>,
    pages: &[ValueId],
    behind: usize,
    xe: Option<&crate::xetex::XeTeX>,
    origins: bool,
    p: &XdvPdf,
) -> Result<bool, Stop> {
    let t0 = std::time::Instant::now();
    let v = cx.values();
    let told = |why: &str| {
        if crate::exec::prof_flag!("PHITEX_TEX_TIME") {
            eprintln!("xdv pdf: ahead: nothing: {why}, {:?}", t0.elapsed());
        }
        Ok(false)
    };
    if p.live || pages.is_empty() {
        return told("no page");
    }
    let (p, head) = inputs(cx, p)?;
    let ids: Vec<u64> = pages.iter().map(|x| x.raw()).collect();
    let mut defs = Defs::default();
    // (not the pages past the frontier's: none of them is written now)
    for &page in &pages[..behind.min(pages.len())] {
        crate::assemble::page_defs(cx, page, xe, &mut defs)?;
        // (a font whose record is not there now)
        let fonts = crate::assemble::page_fonts(v, page);
        if !fonts.iter().all(|f| defs.contains_key(f)) {
            return told("a font without its record");
        }
    }
    let mut slot = guess().locked();
    // (the last link's state; none: the run is at it, or there was none)
    let Some((start, log, last)) = memo().locked().as_ref().and_then(|m| {
        let h = &m.head;
        if (h.mag, &h.comment, &h.name, h.date) != (head.mag, &head.comment, &head.name, head.date)
        {
            return None;
        }
        let base = m.base.clone().filter(|_| *h == head);
        Some((m.start.clone(), m.log.clone(), base))
    }) else {
        return told("no link before");
    };
    let files = (p.files)();
    let mut g = match slot.take() {
        Some(g) if g.head == head && Arc::ptr_eq(&g.start, &start) => g,
        _ => {
            if !still(&log, &*files) {
                return told("a file moved");
            }
            Guess {
                head: head.clone(),
                start: start.clone(),
                base: last.clone(),
                going: None,
            }
        }
    };
    g.base = nearest(g.base, last, &ids);
    let base = g.base.clone();
    let b = base.as_ref().map(|b| b.locked());
    if b.as_ref().is_some_and(|b| b.ids == ids) {
        drop(b);
        *slot = Some(g);
        return told("every page made");
    }
    // (the pages decoded before, and the next to fold; the others' places
    // held by a page that is not shipped, which the fold stops before)
    let at = g.going.as_ref().map_or(0, |x| same_pages(&x.ids, &ids));
    let mut left = 1;
    let none = Arc::new(Walk::none());
    let walks: Vec<Arc<Walk>> = {
        let mut old: phitex_defuse::FxHashMap<u64, &Arc<Walk>> =
            phitex_defuse::FxHashMap::default();
        if let Some(b) = &b {
            old.extend(b.ids.iter().copied().zip(b.walks.iter()));
        }
        if let Some(x) = &g.going {
            old.extend(x.ids.iter().copied().zip(x.walks.iter()));
        }
        pages
            .iter()
            .enumerate()
            .map(|(i, pg)| match old.get(&pg.raw()) {
                Some(w) => Arc::clone(w),
                None if i >= at && i < behind && left > 0 => {
                    left -= 1;
                    Arc::new(Walk::of(v, *pg))
                }
                None => none.clone(),
            })
            .collect()
    };
    let t = std::time::Instant::now();
    let fo = Fold {
        start: &start,
        base: b.as_deref(),
        files: Arc::new(Logged { files, log }),
        mag: head.mag,
        comment: &head.comment,
        defs: &defs,
        origins: origins.then(|| v.instance()),
        threads: 1,
    };
    let going = g
        .going
        .take()
        .and_then(|x| x.on(&ids))
        .unwrap_or_else(|| Going::new(&fo, &ids));
    let from = going.i;
    let until = |i: usize| i > from || i >= behind || Arc::ptr_eq(&walks[i], &none);
    let r = fold_on(&fo, &ids, &walks, true, None, Some(going), &until);
    drop(b);
    if crate::exec::prof_flag!("PHITEX_TEX_TIME") {
        let to = match &r {
            Ok((Folded::Whole(_), _)) => "whole".to_owned(),
            Ok((Folded::Part(x), _)) => x.i.to_string(),
            Err(e) => e.clone(),
        };
        eprintln!(
            "xdv pdf: ahead: {behind} of {} pages behind the frontier, from {from} to {to}: {:?}, in all {:?}",
            ids.len(),
            t.elapsed(),
            t0.elapsed()
        );
    }
    let more = match r {
        Ok((Folded::Whole(b), _)) => {
            g.base = Some(Arc::new(Mutex::new(b)));
            true
        }
        Ok((Folded::Part(x), _)) => {
            let more = x.i > from;
            g.going = Some(x);
            more
        }
        // (an error is its run's to tell, if its pages still make it)
        Err(_) => return Ok(false),
    };
    *slot = Some(g);
    Ok(more)
}

/// The PDF file of `pages` (the end node's, [`crate::assemble`]): its
/// value, or the empty string with no pages or after xdvipdfmx's fatal
/// error (logged as the job's error).
#[allow(clippy::too_many_lines)]
pub(crate) fn file(
    cx: &mut Ctx<'_>,
    pages: &[ValueId],
    xe: Option<&crate::xetex::XeTeX>,
    origins: bool,
    p: &XdvPdf,
) -> Result<ValueId, Stop> {
    let t0 = std::time::Instant::now();
    let v = cx.values();
    if pages.is_empty() {
        return Ok(v.str(""));
    }
    let (p, head) = inputs(cx, p)?;
    let (p, comment, mag) = (&p, head.comment.clone(), head.mag);
    let ids: Vec<u64> = pages.iter().map(|x| x.raw()).collect();
    let t_head = t0.elapsed();
    // (the pages' fonts by id, read before the last link's state is taken:
    // a read that stops the node leaves it in place)
    let mut defs = Defs::default();
    for &page in pages {
        crate::assemble::page_defs(cx, page, xe, &mut defs)?;
    }
    let t_defs = t0.elapsed().saturating_sub(t_head);
    let files = (p.files)();
    // (the start made ahead, waited for where it is being made)
    let ahead = warming().locked().take();
    if let Some(ahead) = ahead {
        let _ = ahead.join();
    }
    // (the last link's state, taken: a build linking meanwhile starts
    // its own; another head of the same session's start (a font loaded
    // since, another build's values): the start and its files' log kept,
    // the pages linked again)
    let mut kept = memo().locked().take().and_then(|mut m| {
        if m.head == head {
            return Some(m);
        }
        let h = &m.head;
        if (h.mag, &h.comment, &h.name, h.date) != (head.mag, &head.comment, &head.name, head.date)
        {
            return None;
        }
        m.head = head.clone();
        m.base = None;
        m.last = None;
        Some(m)
    });
    let t_files = std::time::Instant::now();
    if let Some(m) = &kept
        && !still(&m.log, &*files)
    {
        kept = None;
    }
    // (what was made ahead, of the same head from the same session, its
    // files' questions in the same log; a part being made is waited for)
    let mut guessed = guess().locked().take().filter(|g| {
        !p.live
            && g.head == head
            && kept
                .as_ref()
                .is_some_and(|m| Arc::ptr_eq(&g.start, &m.start))
    });
    let t_files = t_files.elapsed();
    let inst = origins.then(|| v.instance());
    // (every page the last file's: that file)
    if let Some(m) = kept.as_ref()
        && let Some((last, walks, l)) = &m.last
        && *last == ids
    {
        let x = crate::assemble::layout_value(v, l.clone());
        let walks = walks.clone();
        *memo().locked() = kept;
        shown(cx, pages, &walks, &defs, inst);
        if crate::exec::prof_flag!("PHITEX_TEX_TIME") {
            eprintln!(
                "xdv pdf: the last file kept ({} pages), files checked {t_files:?}, {:?}",
                ids.len(),
                t0.elapsed()
            );
        }
        return Ok(x);
    }
    let log: Log = kept.as_ref().map_or_else(Log::default, |m| m.log.clone());
    let logged: Arc<dyn Files> = Arc::new(Logged {
        files: files.clone(),
        log: log.clone(),
    });
    let prev: Vec<Arc<Walk>> = kept
        .as_ref()
        .and_then(|m| m.last.as_ref())
        .map(|l| l.1.clone())
        .unwrap_or_default();
    let t_start = std::time::Instant::now();
    let (start, base) = if let Some(m) = kept {
        let b = guessed.as_mut().and_then(|g| g.base.take());
        (m.start, nearest(m.base, b, &ids))
    } else {
        let dvi_mag = u32::try_from(mag).unwrap_or(0);
        match Session::direct(
            options(p),
            logged.clone(),
            deflate(),
            dvi_mag,
            comment.as_bytes(),
        ) {
            Ok(mut s) => {
                s.set_batch_deflate(batch());
                (Arc::new(Mutex::new(s)), None)
            }
            Err(e) => return Ok(failed(cx, &fatal(&e))),
        }
    };
    let t_start = t_start.elapsed();
    // (every page made ahead: that file)
    let whole = base.as_ref().and_then(|b| b.locked().whole(&ids));
    if let Some((l, walks)) = whole {
        let x = crate::assemble::layout_value(v, l.clone());
        *memo().locked() = Some(Memo {
            head,
            start,
            log,
            base: base.clone(),
            last: Some((ids, walks.clone(), l)),
        });
        shown(cx, pages, &walks, &defs, inst);
        if crate::exec::prof_flag!("PHITEX_TEX_TIME") {
            eprintln!(
                "xdv pdf: every page made ahead, files checked {t_files:?}, in all {:?}",
                t0.elapsed()
            );
        }
        return Ok(x);
    }
    // (a link that compresses: what the last two such did not use dropped)
    packed_next();
    // (each page decoded once while it is the same)
    let t = std::time::Instant::now();
    let n_decoded;
    let walks: Vec<Arc<Walk>> = {
        let b = base.as_ref().map(|b| b.locked());
        let mut old: phitex_defuse::FxHashMap<u64, &Arc<Walk>> =
            prev.iter().map(|w| (w.id, w)).collect();
        if let Some(b) = &b {
            old.extend(b.ids.iter().copied().zip(b.walks.iter()));
        }
        if let Some(g) = guessed.as_ref().and_then(|g| g.going.as_ref()) {
            old.extend(g.ids.iter().copied().zip(g.walks.iter()));
        }
        // (the others side by side)
        let new: Vec<usize> = (0..pages.len())
            .filter(|&i| !old.contains_key(&pages[i].raw()))
            .collect();
        let mut ex = crate::exec::Inner(cx.threads());
        let made = crate::exec::map_on(&mut ex, new.len(), &|k| {
            Arc::new(Walk::of(v, pages[new[k]]))
        });
        n_decoded = new.len();
        let mut made = made.into_iter();
        pages
            .iter()
            .filter_map(|pg| {
                old.get(&pg.raw())
                    .map(|w| Arc::clone(w))
                    .or_else(|| made.next())
            })
            .collect()
    };
    let t_decode = t.elapsed();
    // (a watch's file: the pages that changed written again after the
    // base's, the exact file made when asked)
    if p.live
        && let Some(b) = &base
    {
        let t = std::time::Instant::now();
        let r = live(&b.locked(), &walks, logged.clone(), &defs, inst);
        if let Err(why) = &r
            && crate::exec::prof_flag!("PHITEX_TEX_TIME")
        {
            eprintln!("xdv pdf: live: not ({why}), {:?}", t.elapsed());
        }
        if let Ok((k, l, times)) = r {
            let make = exact_maker(p, &head, &start, b, &log, &ids, &walks, &defs, &comment);
            let l = if k == 0 { l } else { l.live(make) };
            let x = crate::assemble::layout_value(v, l.clone());
            *memo().locked() = Some(Memo {
                head,
                start,
                log,
                base: base.clone(),
                last: Some((ids, walks.clone(), l)),
            });
            shown(cx, pages, &walks, &defs, inst);
            if crate::exec::prof_flag!("PHITEX_TEX_TIME") {
                eprintln!(
                    "xdv pdf: live: {k} of {} pages written again: files checked {t_files:?}, {n_decoded} pages decoded {t_decode:?}, link {:?} ({times}), in all {:?}",
                    pages.len(),
                    t.elapsed(),
                    t0.elapsed()
                );
            }
            return Ok(x);
        }
    }
    let n_ahead;
    let r = {
        let b = base.as_ref().map(|b| b.locked());
        let fo = Fold {
            start: &start,
            base: b.as_deref(),
            files: logged,
            mag,
            comment: &comment,
            defs: &defs,
            origins: inst,
            threads: cx.threads(),
        };
        // (from what was made ahead where that is further on than the
        // base's own state before the first page that differs)
        let from = guessed
            .and_then(|g| g.going)
            .and_then(|g| g.on(&ids))
            .filter(|g| g.i > fo.base.map_or(0, |b| b.begins(&ids)));
        n_ahead = from.as_ref().map_or(0, |g| g.i);
        let r = fold(&fo, &ids, &walks, true, from);
        // (`PHITEX_XDV_CONVERGE_CHECK`, observe: a fold that kept the
        // base's pages from one on made again to the end, the files
        // compared)
        if crate::exec::obs_flag!("PHITEX_XDV_CONVERGE_CHECK")
            && let Ok((nb, t)) = &r
            && let Some(to) = t.to
        {
            let whole = fold(&fo, &ids, &walks, false, None);
            let (a, b) = (
                nb.layout.exact().unwrap_or_default(),
                whole
                    .map(|x| x.0.layout.exact().unwrap_or_default())
                    .unwrap_or_default(),
            );
            let at = a.iter().zip(b.iter()).position(|(x, y)| x != y);
            if let Some(k) = at {
                // (the bytes around the first difference: the object it is in)
                let around = |x: &[u8]| {
                    let from = x[..k]
                        .windows(4)
                        .rposition(|w| w == b" obj")
                        .map_or(k.saturating_sub(120), |p| p.saturating_sub(16));
                    String::from_utf8_lossy(&x[from..(k + 80).min(x.len())]).into_owned()
                };
                eprintln!(
                    "xdv pdf: converge check: at byte {k} (chunks end {:?}), kept: {:?}\n  whole: {:?}",
                    nb.chunks
                        .iter()
                        .scan(0usize, |n, c| {
                            *n += c.len();
                            Some(*n)
                        })
                        .last(),
                    around(&a),
                    around(&b)
                );
                if let Some(d) = std::env::var_os("PHITEX_XDV_CONVERGE_DIR") {
                    let d = std::path::PathBuf::from(d);
                    let _ = std::fs::create_dir_all(&d);
                    let _ = std::fs::write(d.join(format!("kept-{k}.pdf")), a.as_slice());
                    let _ = std::fs::write(d.join(format!("whole-{k}.pdf")), b.as_slice());
                }
            }
            eprintln!(
                "xdv pdf: converge check: {} (pages {}..{} folded, the base's from {}; {} bytes)",
                if a == b {
                    "same".to_owned()
                } else {
                    format!("DIFFERENT at byte {}", at.unwrap_or(a.len().min(b.len())))
                },
                t.from + 1,
                to,
                to + 1,
                a.len()
            );
        }
        r
    };
    let (nb, t) = match r {
        Ok(x) => x,
        Err(e) => return Ok(failed(cx, &e)),
    };
    let t_fold = t0.elapsed();
    let l = nb.layout.clone();
    let x = crate::assemble::layout_value(v, l.clone());
    let t_value = t0.elapsed();
    *memo().locked() = Some(Memo {
        head,
        start,
        log,
        base: Some(Arc::new(Mutex::new(nb))),
        last: Some((ids, walks.clone(), l)),
    });
    shown(cx, pages, &walks, &defs, inst);
    if crate::exec::prof_flag!("PHITEX_TEX_TIME") {
        eprintln!(
            "xdv pdf: from page {} of {} ({n_ahead} made ahead): {} pages folded{}, head {t_head:?}, fonts {t_defs:?}, files checked {t_files:?}, start {t_start:?}, pages decoded {t_decode:?}, fold's start {:?}, converge checks {:?}, walk {:?}, xdvipdfmx pages {:?}, snapshots {:?}, end {:?}{}, layout {:?}, value {:?}, shown {:?}, in all {:?}",
            t.from + 1,
            pages.len(),
            t.done,
            t.to.map_or_else(String::new, |i| format!(", the base's from page {}", i + 1))
                + &if t.kept > 0 {
                    format!(" and {} between", t.kept)
                } else {
                    String::new()
                },
            t.start,
            t.converge,
            t.walk,
            t.pages,
            t.snaps,
            t.end,
            if t.replayed { " (replayed)" } else { "" },
            t.layout,
            t_value.saturating_sub(t_fold),
            t0.elapsed().saturating_sub(t_value),
            t0.elapsed()
        );
    }
    if crate::exec::env_flag!("PHITEX_XDV_DIFF") {
        diff(cx, pages, xe, p, x)?;
    }
    Ok(x)
}

/// A live file's exact file ([`phitex_pdf::Layout::live`]): the fold from
/// base `b` made when asked (the watch idle), and the link's base from
/// then on if the link has not moved on meanwhile.
#[allow(clippy::too_many_arguments)]
fn exact_maker(
    p: &XdvPdf,
    head: &Head,
    start: &Arc<Mutex<Session>>,
    b: &Arc<Mutex<Base>>,
    log: &Log,
    ids: &[u64],
    walks: &[Arc<Walk>],
    defs: &Defs,
    comment: &str,
) -> phitex_pdf::MakeExact {
    let (p, head, start, b, log) = (
        p.clone(),
        head.clone(),
        start.clone(),
        b.clone(),
        log.clone(),
    );
    let (ids, walks, defs, comment) = (
        ids.to_vec(),
        walks.to_vec(),
        defs.clone(),
        comment.to_owned(),
    );
    Arc::new(move || {
        let logged: Arc<dyn Files> = Arc::new(Logged {
            files: (p.files)(),
            log: log.clone(),
        });
        let r = fold(
            &Fold {
                start: &start,
                base: Some(&b.locked()),
                files: logged,
                mag: head.mag,
                comment: &comment,
                defs: &defs,
                origins: None,
                threads: 1,
            },
            &ids,
            &walks,
            true,
            None,
        );
        let (nb, _) = r.map_err(|e| phitex_pdf::PdfError::Pdf(String::new(), e))?;
        let l = nb.layout.clone();
        // (the link's base from now on, unless it moved on meanwhile)
        let mut m = memo().locked();
        if let Some(m) = m.as_mut()
            && m.head == head
            && m.base.as_ref().is_some_and(|x| Arc::ptr_eq(x, &b))
        {
            m.base = Some(Arc::new(Mutex::new(nb)));
            if let Some(last) = m.last.as_mut()
                && last.0 == ids
            {
                last.2 = l.clone();
            }
        }
        Ok(l)
    })
}

/// The pages' identities for a viewer (`crate::pdfout::SHOWN`), and the
/// glyph origins of pages kept from an earlier file whose writer kept
/// none.
fn shown(
    cx: &mut Ctx<'_>,
    pages: &[ValueId],
    walks: &[Arc<Walk>],
    defs: &Defs,
    origins: Option<u64>,
) {
    let v = cx.values();
    if let Some(inst) = origins {
        for p in walks {
            if !crate::origins::has(inst, p.id) {
                let mut w = DviWriter::new_xdv_ops(1000, "");
                let _ = walk(&mut w, p, defs, Some(inst));
            }
        }
    }
    let shown = v.list(
        pages
            .iter()
            .map(|&p| v.int(i64::from_ne_bytes(v.stable_raw(p).to_ne_bytes())))
            .collect(),
    );
    cx.contribute(v.field(crate::pdfout::SHOWN), v.seq_unit(shown));
}

/// The file's layout: the pages' chunks (each with the objects that begin
/// in it, from the cross-reference section), the end before that section,
/// the section, each object's place.
fn layout(chunks: &[Arc<[u8]>], tail: &[u8], s: &Session) -> Option<phitex_pdf::Layout> {
    let xw = s.xref_written()?;
    let mut starts = Vec::with_capacity(chunks.len());
    let mut at = 0usize;
    for c in chunks {
        starts.push(at);
        at += c.len();
    }
    let cut = xw.startxref.checked_sub(at)?;
    if cut > tail.len() {
        return None;
    }
    let mut objs: Vec<Vec<(usize, usize)>> = vec![Vec::new(); chunks.len() + 1];
    let mut places = Vec::with_capacity(xw.entries.len());
    for (n, e) in xw.entries.iter().enumerate() {
        // (the cross-reference stream's own: free, the places staying by
        // number; a live file's pages written again are numbered past it)
        if Some(n) == xw.stream.map(|x| x as usize) {
            places.push(phitex_pdf::Place::Free);
            continue;
        }
        let place = match e.kind {
            1 => {
                let off = e.field2 as usize;
                if off >= at {
                    objs[chunks.len()].push((n, off - at));
                } else {
                    // (the last chunk that begins at or before it: empty
                    // chunks hold no object)
                    let c = starts.partition_point(|&s| s <= off) - 1;
                    let c = (0..=c).rev().find(|&c| !chunks[c].is_empty())?;
                    objs[c].push((n, off - starts[c]));
                }
                phitex_pdf::Place::Direct
            }
            2 => phitex_pdf::Place::In(e.field2 as usize, u32::from(e.field3)),
            _ => phitex_pdf::Place::Free,
        };
        places.push(place);
    }
    // (the cross-reference stream the last object: not among them)
    while places.len() > 1 && places.last() == Some(&phitex_pdf::Place::Free) {
        places.pop();
    }
    for o in &mut objs {
        o.sort_unstable_by_key(|x| x.1);
    }
    let mut bytes = phitex_pdf::PdfBytes::new();
    for (c, o) in chunks.iter().zip(&objs) {
        if !c.is_empty() {
            bytes.push(phitex_pdf::Chunk {
                bytes: c.clone(),
                objs: o.clone(),
            });
        }
    }
    let hex = |b: &[u8]| {
        b.iter().fold(String::new(), |mut s, x| {
            use std::fmt::Write as _;
            let _ = write!(s, "{x:02X}");
            s
        })
    };
    let id = format!("/ID [<{}> <{}>]", hex(&xw.id[0]), hex(&xw.id[1]));
    let end = phitex_pdf::Linked {
        chunk: phitex_pdf::Chunk {
            bytes: Arc::from(&tail[..cut]),
            objs: objs.pop().unwrap_or_default(),
        },
        xref: Arc::from(&tail[cut..]),
        places,
        streams: xw.stream.is_some(),
        root: xw.root as usize,
        info: xw.info.map(|i| i as usize),
        id: Arc::from(id.into_bytes()),
    };
    Some(phitex_pdf::Layout::linked(bytes, end))
}

/// xdvipdfmx stopped: `msg` is the job's error (the log's, a diagnostic),
/// and there is no file, as after `xdvipdfmx` failing.
fn failed(cx: &mut Ctx<'_>, msg: &str) -> ValueId {
    let v = cx.values();
    // (xelatex: the driver's error on the terminal, then XeTeX's
    // `Error 256 (driver return code) generating output;`, no PDF file,
    // `crate::log::driver_end`)
    let e = v.list(vec![v.str(crate::log::DRIVER), v.str(msg)]);
    cx.contribute(v.field("log"), v.seq_unit(e));
    cx.contribute(v.field(crate::run::LOG_ERRORS), v.int(1));
    v.str("")
}

/// `PHITEX_XDV_DIFF=1` (the differential check): the same pages written
/// as XDV and made a PDF by the xdvipdfmx port, compared with the file
/// made here, the verdict on standard error (`xdv-diff: same ...` or
/// `xdv-diff: DIFFERENT ...`); with `PHITEX_XDV_DIFF_DIR`, both files
/// written there.
fn diff(
    cx: &mut Ctx<'_>,
    pages: &[ValueId],
    xe: Option<&crate::xetex::XeTeX>,
    p: &XdvPdf,
    direct: ValueId,
) -> Result<(), Stop> {
    let v = cx.values();
    let xdv = crate::assemble::dvi_file(cx, pages, None, xe, false)?;
    let xdv = crate::assemble::file_bytes_shared(v, xdv);
    let ours = crate::assemble::file_bytes_shared(v, direct);
    let port = Session::convert(options(p), (p.files)(), deflate(), &xdv);
    let line = match &port {
        Ok(b) if *b == *ours => {
            format!("xdv-diff: same ({} bytes, {} pages)", b.len(), pages.len())
        }
        Ok(b) => {
            let at = b
                .iter()
                .zip(ours.iter())
                .take_while(|(a, c)| a == c)
                .count();
            format!(
                "xdv-diff: DIFFERENT at byte {at}: the port's {} bytes, the direct file's {} ({} pages)",
                b.len(),
                ours.len(),
                pages.len()
            )
        }
        Err(e) => format!("xdv-diff: the port failed: {e}"),
    };
    eprintln!("{line}");
    if let Some(d) = std::env::var_os("PHITEX_XDV_DIFF_DIR") {
        let d = std::path::PathBuf::from(d);
        let _ = std::fs::create_dir_all(&d);
        let _ = std::fs::write(d.join(format!("{}.direct.pdf", p.name)), ours.as_slice());
        let _ = std::fs::write(d.join(format!("{}.xdv", p.name)), xdv.as_slice());
        if let Ok(b) = &port {
            let _ = std::fs::write(d.join(format!("{}.port.pdf", p.name)), b);
        }
    }
    Ok(())
}

/// A XeTeX page's PDF of its own while the evaluation streams its pages
/// (`crate::exec::Progress::set_streaming`): a child of the run that
/// shipped it (`[page, node, i]`: the page's entry, the run's node, its
/// place among the run's shipouts), made only while streaming. Its file
/// is xdvipdfmx's of that page alone, on a session of its own begun from
/// the options, config and maps the build's link begins from; the page's
/// fonts numbered by themselves (a DVI font number is no part of a PDF).
/// Exact where the pages before it leave no colour carried in and it
/// draws with nothing another page makes: no `pdf:` special but those
/// that draw nothing (annotations, links, destinations, outlines, the
/// document's information) and literal code that names no resource.
/// Contributes nothing.
pub(crate) struct XdvPage {
    pub(crate) stream: Arc<std::sync::atomic::AtomicBool>,
    pub(crate) watch: Arc<std::sync::RwLock<Option<crate::exec::Watch>>>,
    pub(crate) xe: Arc<std::sync::OnceLock<crate::xetex::XeTeX>>,
    /// Where its pages' files begin from: this engine's own (a process
    /// with two documents, or two tests at once, made each other's pages
    /// from a session one of them had just replaced, with none of the
    /// glyphs its pages so far used).
    pub(crate) start: Arc<AloneStart>,
    /// Origins are made (`Ops::origins`): a page streamed keeps its
    /// glyphs, its origins made when asked
    /// (`crate::origins::StreamedOrigins`), matched against the document
    /// files cut (`Ops::docs`).
    pub(crate) origins: Arc<std::sync::atomic::AtomicBool>,
    pub(crate) docs: crate::api::DocFiles,
}

/// The session a XeTeX page's file of its own begins from
/// ([`XdvPage`]), by what it is made of: the values' table, `\mag`, the
/// preamble's comment, the PDF's name and date; and the characters the
/// pages' files so far used of each font (`Session::widen_used`).
pub(crate) type AloneStart = Mutex<
    Option<(
        (u64, i32, String, String, (i64, i32)),
        Arc<Mutex<Session>>,
        Arc<Mutex<UsedSeen>>,
    )>,
>;

/// The characters the pages' files used of each font
/// (`phitex_xdvipdfmx::api::Session::widen_used`).
type UsedSeen = std::collections::BTreeMap<Vec<u8>, Vec<u8>>;

/// The colour stack commands among a XeTeX page's specials, in order
/// (`color push`, `color pop`, `color` a value set; dvipdfmx's
/// `pdf:bcolor`, `pdf:ecolor`): one stack, as xdvipdfmx keeps it.
fn xdv_color_ops(ops: &[Op]) -> Vec<crate::exec::ColorOp> {
    use phitex_pdf::ColorStackCmd as C;
    let mut out = Vec::new();
    for o in ops {
        let Op::Special(s) = o else { continue };
        let t = s.trim_ascii();
        let c = if let Some(r) = t.strip_prefix(b"color") {
            let r = r.trim_ascii();
            if let Some(x) = r.strip_prefix(b"push") {
                C::Push(x.trim_ascii().to_vec())
            } else if r.starts_with(b"pop") {
                C::Pop
            } else {
                C::Set(r.to_vec())
            }
        } else if let Some(x) = t.strip_prefix(b"pdf:bcolor") {
            C::Push(x.trim_ascii().to_vec())
        } else if t.starts_with(b"pdf:ecolor") {
            C::Pop
        } else {
            continue;
        };
        out.push((0, c));
    }
    out
}

/// A `pdf:` special's command and the rest (`pdf: econtent`'s space
/// skipped), none for another special.
fn pdf_special(s: &[u8]) -> Option<(&[u8], &[u8])> {
    let t = s.trim_ascii().strip_prefix(b"pdf:")?.trim_ascii_start();
    // (the command's letters: `pdf:bann<<...>>` has no space after it)
    let n = t
        .iter()
        .position(|c| !c.is_ascii_alphabetic())
        .unwrap_or(t.len());
    Some((&t[..n], t[n..].trim_ascii_start()))
}

/// Whether a special makes or adds to one of the document's named objects
/// (`pdf:obj @x`, `pdf:put @x` but the page's own, `pdf:stream @x`,
/// `pdf:fstream @x`): what a page's file of its own makes again first,
/// for the pages before it ([`crate::exec::Progress::doc_specials_before`]).
fn doc_special(s: &[u8]) -> bool {
    let Some((cmd, rest)) = pdf_special(s) else {
        return false;
    };
    let own = [
        &b"@resources"[..],
        b"@thispage",
        b"@thisannot",
        b"@prevpage",
        b"@nextpage",
        b"@xpos",
        b"@ypos",
    ];
    matches!(cmd, b"obj" | b"put" | b"stream" | b"fstream")
        && rest.starts_with(b"@")
        && !own.iter().any(|o| rest.starts_with(o))
}

/// Whether a XeTeX page's specials draw only with what its own file has,
/// the document's named objects of the pages before it made again first:
/// none it does not know (a form used that no special of the page makes,
/// `pdf:uxobj`; a `pdf:` special of another kind).
fn xdv_alone_exact(ops: &[Op]) -> bool {
    const KNOWN: &[&[u8]] = &[
        b"bann",
        b"eann",
        b"ann",
        b"dest",
        b"out",
        b"outline",
        b"docinfo",
        b"docview",
        b"pagesize",
        b"bcolor",
        b"ecolor",
        b"link",
        b"tounicode",
        b"mapline",
        b"mapfile",
        b"obj",
        b"put",
        b"stream",
        b"fstream",
        b"btrans",
        b"etrans",
        b"bcontent",
        b"econtent",
        b"literal",
        b"code",
        b"content",
        b"direct",
        b"image",
        b"bxobj",
        b"exobj",
        b"bxform",
        b"exform",
        b"close",
        b"bead",
        b"thread",
        b"names",
        b"bgcolor",
        b"setlinewidth",
        b"setlinedash",
        b"setmiterlimit",
        b"setlinejoin",
        b"setlinecap",
        b"uxobj",
        b"usexobj",
        b"majorversion",
        b"minorversion",
        b"version",
        b"pagecolor",
    ];
    // (the forms the page makes itself: those it may use)
    let made: Vec<&[u8]> = ops
        .iter()
        .filter_map(|o| match o {
            Op::Special(s) => pdf_special(s),
            _ => None,
        })
        .filter(|(c, _)| matches!(*c, b"bxobj" | b"bxform"))
        .filter_map(|(_, r)| r.split(u8::is_ascii_whitespace).next())
        .collect();
    ops.iter().all(|o| {
        let Op::Special(s) = o else { return true };
        let Some((cmd, rest)) = pdf_special(s) else {
            return true;
        };
        if matches!(cmd, b"uxobj" | b"usexobj") {
            let name = rest
                .split(u8::is_ascii_whitespace)
                .next()
                .unwrap_or_default();
            return made.contains(&name);
        }
        KNOWN.contains(&cmd)
    })
}

/// The specials that put a page's colour stack where `start` says, at its
/// start: the stack's entries pushed, then its current value (one stack,
/// xdvipdfmx's; [`xdv_color_ops`]).
fn color_prelude(start: &crate::exec::ColorStart) -> Vec<Op> {
    let mut out = Vec::new();
    for (_, stack, cur) in start {
        let mut vals: Vec<&Option<Vec<u8>>> = stack.iter().collect();
        vals.push(cur);
        // (the bottom one the stack's own unless set: then set first)
        if let Some(Some(v)) = vals.first() {
            let mut sp = b"color ".to_vec();
            sp.extend(v);
            out.push(Op::Special(sp));
        }
        for v in vals.iter().skip(1) {
            let mut sp = b"color push ".to_vec();
            sp.extend(v.as_deref().unwrap_or(b"gray 0"));
            out.push(Op::Special(sp));
        }
    }
    out
}

impl phitex_defuse::Operation for XdvPage {
    fn name(&self) -> &'static str {
        "xdvpage"
    }
    fn contributes(
        &self,
        _: &[ValueId],
        _: &phitex_defuse::Values,
        _: phitex_defuse::Field,
    ) -> bool {
        false
    }
    #[allow(clippy::too_many_lines)]
    fn run(&self, cx: &mut Ctx<'_>) -> Result<ValueId, Stop> {
        let _nt = crate::exec::NodeTimer::new(self.name(), cx.node().raw());
        let v = cx.values();
        if !self.stream.load(std::sync::atomic::Ordering::Relaxed) {
            return Ok(ValueId::UNIT);
        }
        let (page, node, i) = match cx.args() {
            [p, n, i, ..] => (*p, int_of(v, *n), int_of(v, *i)),
            _ => return Ok(ValueId::UNIT),
        };
        let Some(xe) = self.xe.get() else {
            return Ok(ValueId::UNIT);
        };
        let Some(p) = xe.pdf.as_ref() else {
            return Ok(ValueId::UNIT);
        };
        let progress = self
            .watch
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(|w| w.progress.clone());
        let Some(progress) = progress.filter(|p| p.streams()) else {
            return Ok(ValueId::UNIT);
        };
        let Some(k) = u32::try_from(i)
            .ok()
            .and_then(|i| progress.page_of(node.cast_unsigned(), i))
        else {
            return Ok(ValueId::UNIT);
        };
        // (the page with its sealed lines, its fonts, `\mag` and the
        // preamble's comment: read as the end node reads them)
        let (filled, _) = crate::assemble::fill_sealed_pages(cx, vec![page])?;
        let Some(&page) = filled.first() else {
            return Ok(ValueId::UNIT);
        };
        let mut defs = Defs::default();
        crate::assemble::page_defs(cx, page, Some(xe), &mut defs)?;
        let comment = crate::assemble::field(cx, "dvicomment")?
            .map(|x| str_of(v, x))
            .unwrap_or_default();
        let mag =
            i32::try_from(crate::assemble::field(cx, "param:mag")?.map_or(1000, |x| int_of(v, x)))
                .unwrap_or(1000);
        let w = Walk::of(v, page);
        let nums: std::collections::BTreeMap<u32, u32> = defs
            .keys()
            .copied()
            .collect::<std::collections::BTreeSet<u32>>()
            .into_iter()
            .zip(1..)
            .collect();
        let mut dw = DviWriter::new_xdv_ops(mag, &comment);
        dw.set_font_numbers(Arc::new(nums));
        // (origins on: its glyphs kept as the walk shows them, by its
        // identity, as the end node's walk keeps them)
        let origins = self
            .origins
            .load(std::sync::atomic::Ordering::Relaxed)
            .then(|| v.instance());
        let Some(ops) = walk(&mut dw, &w, &defs, origins) else {
            return Ok(ValueId::UNIT);
        };
        let origins = origins.and_then(|inst| {
            crate::origins::StreamedOrigins::of(inst, w.id, &self.docs, progress.document(), true)
        });
        let id = (node.cast_unsigned(), u32::try_from(i).unwrap_or(u32::MAX));
        progress.page_colors(id, xdv_color_ops(&ops), v);
        progress.page_doc_specials(
            id,
            ops.iter()
                .filter_map(|o| match o {
                    Op::Special(s) if doc_special(s) => Some(s.clone()),
                    _ => None,
                })
                .collect(),
        );
        let hash = phitex_defuse::hash_words(0x7864_7670, &[v.digest(page)]);
        // (made beside the evaluation, which goes on at once: of what it
        // owns, `Progress::stream_page_beside`)
        let (p, inst, prog, at) = (
            p.clone(),
            v.instance(),
            progress.clone(),
            self.start.clone(),
        );
        cx.told_outside();
        let writer = (cx.node().raw(), id);
        progress.stream_page_beside(k, hash, writer, origins, Box::new(move |start, last| {
            let progress = prog;
            let t0 = std::time::Instant::now();
            // (the document's named objects the pages before it made, made
            // again first; the colours they leave it pushed)
            let before = progress.doc_specials_before(k);
            // (the file's key: the page, those and the colours; the file
            // told last of the same key not made again)
            let file = {
                use std::hash::{Hash, Hasher};
                let mut h = phitex_defuse::FxHasher::default();
                (hash, &before, start).hash(&mut h);
                h.finish()
            };
            if last == Some(file) {
                return Some(crate::exec::Made::Same);
            }
            let mut all: Vec<Op> = before
                .iter()
                .flatten()
                .map(|s| Op::Special(s.clone()))
                .collect();
            all.extend(start.map(color_prelude).unwrap_or_default());
            all.extend(ops.iter().cloned());
            let pdf = xdv_alone(&at, &p, inst, mag, &comment, &all)?;
            // (exact where both are known; a colour carried in and not
            // known: drawn from none, told exact later only if none is)
            let exact = xdv_alone_exact(&ops) && before.is_some();
            if crate::exec::obs_flag!("PHITEX_STREAM_TRACE") {
                if !exact {
                    trace_not_exact(k, start, &ops);
                }
                eprintln!(
                    "stream: page {k} exact {exact}, {} bytes, 0 commands kept, evaluation {}, {:.2} ms",
                    pdf.len(),
                    progress.evaluation(),
                    t0.elapsed().as_secs_f64() * 1e3
                );
                // (`PHITEX_STREAM_DUMP=<dir>`: each page's file kept there)
                if let Some(d) = std::env::var_os("PHITEX_STREAM_DUMP") {
                    let f = std::path::Path::new(&d)
                        .join(format!("e{}-p{k}.pdf", progress.evaluation()));
                    let _ = std::fs::write(f, &pdf);
                }
            }
            // (made before the pages before it are known: made again from
            // what they leave it, once known, `Progress::page_colors`)
            let remake: Option<crate::exec::Remake> = start.is_none().then(|| {
                let (p, prog, ops, at) = (p.clone(), progress.clone(), ops.clone(), at.clone());
                let comment = comment.clone();
                Box::new(move |_: Option<&Values>, start: &crate::exec::ColorStart| {
                    let before = prog.doc_specials_before(k)?;
                    let mut all: Vec<Op> = before.iter().map(|s| Op::Special(s.clone())).collect();
                    all.extend(color_prelude(start));
                    all.extend(ops.iter().cloned());
                    let pdf = xdv_alone(&at, &p, inst, mag, &comment, &all)?;
                    Some((pdf, xdv_alone_exact(&ops)))
                }) as crate::exec::Remake
            });
            Some(crate::exec::Made::File(pdf, exact, remake, file))
        }));
        Ok(ValueId::UNIT)
    }
}

/// Why XeTeX page `k`'s file is not exact (`PHITEX_STREAM_TRACE`): the
/// colours carried in, its first specials of a kind not known.
fn trace_not_exact(k: u64, start: Option<&crate::exec::ColorStart>, ops: &[Op]) {
    let why: Vec<String> = ops
        .iter()
        .filter_map(|o| match o {
            Op::Special(s) if !xdv_alone_exact(std::slice::from_ref(o)) => {
                Some(String::from_utf8_lossy(&s[..s.len().min(60)]).into_owned())
            }
            _ => None,
        })
        .take(3)
        .collect();
    eprintln!("stream: xdv page {k} not exact: colours {start:?}, specials {why:?}");
}

/// The PDF of a XeTeX page alone, of its operations `ops`
/// ([`XdvPage`]).
fn xdv_alone(
    at: &AloneStart,
    p: &XdvPdf,
    inst: u64,
    mag: i32,
    comment: &str,
    ops: &[Op],
) -> Option<Vec<u8>> {
    let key = (inst, mag, comment.to_owned(), p.name.clone(), p.date);
    let files = (p.files)();
    let (start, seen) = {
        let mut g = at.locked();
        match g.as_ref() {
            Some((k, s, u)) if *k == key => (s.clone(), u.clone()),
            _ => {
                let mut s = Session::direct(
                    options(p),
                    files.clone(),
                    deflate(),
                    u32::try_from(mag).unwrap_or(0),
                    comment.as_bytes(),
                )
                .ok()?;
                s.set_batch_deflate(batch());
                let s = Arc::new(Mutex::new(s));
                let u = Arc::new(Mutex::new(UsedSeen::new()));
                *g = Some((key, s.clone(), u.clone()));
                (s, u)
            }
        }
    };
    let mut s = start.locked().snapshot();
    s.set_files(files);
    let chunk: Arc<[u8]> = Arc::from(s.page_ops(ops).ok()?.pdf);
    // (each font with every glyph the pages' files so far used: its
    // subset the same from page to page, compressed once)
    s.widen_used(&mut seen.locked());
    // (the glyph list read once for the build's pages' files)
    start.locked().adopt_memos(&s);
    let (tail, _) = s.finish_recorded().ok()?;
    let l = layout(&[chunk], &tail, &s)?;
    l.exact().ok().map(|b| b.as_ref().clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// One file whose bytes and stamp the test sets, its reads counted.
    struct One {
        bytes: Mutex<Arc<[u8]>>,
        stamp: Mutex<Option<Vec<u8>>>,
        reads: AtomicUsize,
    }

    impl Files for One {
        fn find(&self, _: &[u8], _: Format, _: &[u8]) -> Option<Vec<u8>> {
            Some(b"/doc/font.otf".to_vec())
        }
        fn read(&self, _: &[u8]) -> Option<Arc<[u8]>> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            // (a fresh copy each time, as a host reading the disk gives)
            Some(Arc::from(&**self.bytes.locked()))
        }
        fn stamp(&self, _: &[u8]) -> Option<Vec<u8>> {
            self.stamp.locked().clone()
        }
    }

    /// A link's files checked again read no file whose stamp is the one
    /// it had when read: a font of the document's own is not read again
    /// at every edit; a stamp that moved reads it, the same bytes keep
    /// the link (and the new stamp, read no more), other bytes drop it.
    #[test]
    fn no_file_read_again_while_its_stamp_is_the_same() {
        let f = Arc::new(One {
            bytes: Mutex::new(Arc::from(&b"font"[..])),
            stamp: Mutex::new(Some(b"s1".to_vec())),
            reads: AtomicUsize::new(0),
        });
        let log = Log::default();
        let logged = Logged {
            files: f.clone(),
            log: log.clone(),
        };
        let p = logged
            .find(b"font.otf", Format::OpenType, b"dvipdfmx")
            .unwrap();
        logged.read(&p);
        assert_eq!(f.reads.load(Ordering::Relaxed), 1);
        for _ in 0..3 {
            assert!(still(&log, &*f));
        }
        assert_eq!(
            f.reads.load(Ordering::Relaxed),
            1,
            "read again, stamp unmoved"
        );
        // (touched, same bytes: read once, then known by its new stamp)
        *f.stamp.locked() = Some(b"s2".to_vec());
        assert!(still(&log, &*f));
        assert!(still(&log, &*f));
        assert_eq!(f.reads.load(Ordering::Relaxed), 2);
        // (changed: the link's files are not the same)
        *f.stamp.locked() = Some(b"s3".to_vec());
        *f.bytes.locked() = Arc::from(&b"other"[..]);
        assert!(!still(&log, &*f));
        // (a host with no stamps: read and compared each time)
        *f.stamp.locked() = None;
        let log2 = Log::default();
        let logged = Logged {
            files: f.clone(),
            log: log2.clone(),
        };
        logged.read(b"/doc/font.otf");
        let before = f.reads.load(Ordering::Relaxed);
        assert!(still(&log2, &*f));
        assert_eq!(f.reads.load(Ordering::Relaxed), before + 1);
    }
}
